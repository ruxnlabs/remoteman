//! The window's parts: the unified title bar, the three pages, the news line and the dialogs.
//! Each system's app wraps them with its own window chrome and frame.

use gpui::{AnyElement, App, ClickEvent, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px};
use remoteman_ui::app_window as ui;
use remoteman_ui::components::{BtnKind, large_btn, pill_badge};
use remoteman_ui::shell::{self, TabItem, TitleBarChrome};
use remoteman_ui::theme::{LOOK_ACCENTS, LOOK_BACKDROPS, LOOK_THEMES, monospace_family};
use remoteman_ui::{Palette, drive};

use crate::words::{code, sentence, short_key};
use crate::{Act, Device, Dialog, Do, Host, Look, Page, Permit, Reach, Update};

/// A button's handler that does `what`.
pub fn on(act: &Act, what: Do) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let act = act.clone();
    move |_, window, cx| {
        act(what.clone(), window, cx);
        window.refresh();
    }
}

/// A switch's handler: `what` with what it was switched to.
pub fn on_switch(act: &Act, what: fn(bool) -> Do) -> impl Fn(bool, &mut Window, &mut App) + 'static {
    let act = act.clone();
    move |now, window, cx| {
        act(what(now), window, cx);
        window.refresh();
    }
}

/// One card of a page: a heading, and rows or anything else under it.
pub struct Card {
    heading: Option<String>,
    lines: Vec<Line>,
}

enum Line {
    Row { title: String, words: Option<String>, right: Option<AnyElement> },
    Other(AnyElement),
}

impl Card {
    pub fn new(heading: Option<&str>) -> Card {
        Card { heading: heading.map(str::to_owned), lines: Vec::new() }
    }

    /// A setting: its title and the words under it on the left, a control on the right.
    pub fn row(&mut self, title: &str, words: Option<&str>, right: Option<AnyElement>) -> &mut Card {
        self.lines.push(Line::Row { title: title.to_owned(), words: words.map(str::to_owned), right });
        self
    }

    /// Something else in the card: an inset under a row, a caption.
    pub fn add(&mut self, element: AnyElement) -> &mut Card {
        self.lines.push(Line::Other(element));
        self
    }

    fn draw(self, p: &Palette) -> AnyElement {
        let mut rows = Vec::with_capacity(self.lines.len());
        for line in self.lines {
            match line {
                Line::Row { title, words, right } => {
                    let first = rows.is_empty();
                    rows.push(ui::row(&title, words.as_deref(), right, first, p));
                }
                Line::Other(element) => rows.push(element),
            }
        }
        ui::section(self.heading.as_deref(), rows, p)
    }
}

/// The page's cards, as they are added: a heading starts a new one.
struct Cards {
    title: String,
    done: Vec<Card>,
    card: Card,
}

impl Cards {
    fn new(title: &str) -> Cards {
        Cards { title: title.to_owned(), done: Vec::new(), card: Card::new(None) }
    }

    fn row(&mut self, title: &str, words: Option<&str>, right: Option<AnyElement>) {
        self.card.row(title, words, right);
    }

    fn add(&mut self, element: AnyElement) {
        self.card.add(element);
    }

    fn heading(&mut self, heading: &str) {
        self.push(Card::new(Some(heading)));
    }

    /// A card of the app's own, after what is there.
    fn push(&mut self, card: Card) {
        let before = std::mem::replace(&mut self.card, card);
        if !before.lines.is_empty() || before.heading.is_some() {
            self.done.push(before);
        }
    }

    fn done(mut self, p: &Palette) -> Vec<AnyElement> {
        self.push(Card::new(None));
        let mut parts = vec![ui::page_title(&self.title, p)];
        parts.extend(self.done.into_iter().map(|card| card.draw(p)));
        parts
    }
}

/// What only one system's app has, put in fixed places on the pages.
#[derive(Default)]
pub struct Extras {
    /// Sharing: cards after the pairing row (getting in, the picture, this app).
    pub sharing: Vec<Card>,
    /// Devices: under a paired device's row, by its fingerprint (what it may do).
    pub device: Vec<(String, AnyElement)>,
    /// Devices: cards after the paired devices (security).
    pub devices: Vec<Card>,
    /// Devices: cards before Recent connections (how a locked computer lets a device in).
    pub devices_end: Vec<Card>,
    /// About: rows under the host's.
    pub about: Vec<(String, Option<String>)>,
    /// About: the updates' cards, in place of the host's (an app that updates itself).
    pub updates: Option<Vec<Card>>,
    /// A dialog of the app's own, when none of the window's is showing.
    pub dialog: Option<AnyElement>,
}

/// Everything the window draws, besides the titlebar.
pub struct Frame<'a> {
    pub host: &'a Host,
    pub page: Page,
    pub look: Look,
    /// The drop-down that is open, by its id.
    pub open_menu: Option<&'a str>,
    pub news: Option<&'a str>,
    pub dialog: Option<&'a Dialog>,
    pub extras: Extras,
}

/// The unified 52px title bar: live host status pill on the left, page tabs centered, and a quick
/// pairing button on the right while sharing is on and pairing isn't open yet.
pub fn title_bar(frame: &Frame, act: &Act, chrome: &TitleBarChrome, p: &Palette) -> Div {
    let tab = |page: Page, label: &str| TabItem::new(page.tag(), label, frame.page == page, on(act, Do::Page(page)));
    let tabs = vec![
        tab(Page::Sharing, "Sharing"),
        tab(Page::Devices, "Devices"),
        tab(Page::About, "About"),
    ];
    let right = if frame.host.sharing() && !frame.host.pairing {
        vec![shell::bar_pill("tb-pair", "Pair a device…", false, p, on(act, Do::Pair(true))).into_any_element()]
    } else {
        Vec::new()
    };
    shell::title_bar(Some(state_pill(frame.host, p)), tabs, right, chrome, p)
}

/// The active page, centered and scrollable under the title bar.
pub fn body(frame: &mut Frame, act: &Act, p: &Palette) -> AnyElement {
    let extras = std::mem::take(&mut frame.extras.sharing);
    let parts = match frame.page {
        Page::Sharing => sharing(frame.host, extras, act, p),
        Page::Devices => devices(frame, act, p),
        Page::About => about(frame, act, p),
    };
    div()
        .id("page")
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(p.main_bg)
        .overflow_y_scroll()
        .child(
            div()
                .w_full()
                .max_w(px(868.0))
                .mx_auto()
                .px(px(28.0))
                .pt(px(20.0))
                .pb(px(28.0))
                .flex()
                .flex_col()
                .gap(px(14.0))
                .children(parts),
        )
        .into_any_element()
}

/// The news line and the dialog, over the window. One dialog at a time: the window's own first
/// (the pairing question before all), then the app's.
pub fn overlays(frame: &mut Frame, act: &Act, p: &Palette) -> Vec<AnyElement> {
    let mut over = Vec::new();
    if let Some(news) = frame.news {
        over.push(ui::toast(news, p, on(act, Do::NewsClosed)));
    }
    match frame.dialog {
        Some(dialog) => over.push(draw_dialog(dialog, act, p)),
        None => over.extend(frame.extras.dialog.take()),
    }
    over
}

/// The host's state in a word or two, shown in the title bar.
pub fn state_pill(host: &Host, p: &Palette) -> AnyElement {
    let (fg, bg, words) = match &host.reach {
        Reach::Asking => (p.muted, p.surface0, "Asking the host…"),
        Reach::Down { pill, .. } => (p.red, p.red_bg, pill.as_str()),
        Reach::Paused => (p.amber, p.amber_bg, "Paused"),
        Reach::Sharing if host.connected => (p.green, p.green_bg, "Device connected"),
        Reach::Sharing => (p.green, p.green_bg, "Sharing on"),
    };
    drive::text(words);
    pill_badge(words, fg, bg, true).flex_shrink_0().whitespace_nowrap().into_any_element()
}

// ---- The pages ----

fn sharing(host: &Host, extras: Vec<Card>, act: &Act, p: &Palette) -> Vec<AnyElement> {
    let mut c = Cards::new("Sharing");
    if let Some(u) = &host.update {
        update_notice(host, u, &mut c, act, p);
    }
    let machine = host.machine;
    let on_now = host.sharing();
    let words = if on_now { format!("Sharing {}. Paired devices can connect while it is on.", host.name) } else { "Off: no device can connect.".to_owned() };
    let share = format!("Share this {machine}");
    let can_switch = match &host.reach {
        Reach::Asking => false,
        Reach::Down { startable, .. } => *startable,
        Reach::Paused | Reach::Sharing => true,
    };
    c.row(&share, Some(&words), Some(ui::switch("share", &share, on_now, can_switch, p, on_switch(act, Do::Share))));
    if let Reach::Down { title, words, .. } = &host.reach {
        c.row(title, Some(words), None);
    } else if let Some((title, lines)) = &host.status {
        let mut buttons: Vec<AnyElement> = Vec::new();
        if host.connected {
            if host.can_send_file {
                buttons.push(ui::button("send", "Send a file…", BtnKind::Secondary, true, p, on(act, Do::SendFile)));
            }
            buttons.push(ui::button("drop", "Disconnect", BtnKind::Secondary, true, p, on(act, Do::Disconnect)));
        }
        let right = (!buttons.is_empty()).then(|| div().flex().gap(px(8.0)).children(buttons).into_any_element());
        c.row(title, Some(&lines.join("\n")), right);
    }
    if on_now {
        if host.pairing {
            c.row("Pairing is open", Some("It accepts one new device, then closes. You are asked here before it is let in."), Some(ui::button("pair-off", "Cancel", BtnKind::Secondary, true, p, on(act, Do::Pair(false)))));
        } else {
            let words = format!("On the device, choose Pair a computer and pick this {machine}, or enter its address. You compare a six-digit code here.");
            c.row("Pair a device", Some(&words), Some(ui::button("pair-on", "Pair a device…", BtnKind::Primary, true, p, on(act, Do::Pair(true)))));
        }
    }
    for card in extras {
        c.push(card);
    }
    c.done(p)
}

fn devices(frame: &mut Frame, act: &Act, p: &Palette) -> Vec<AnyElement> {
    let host = frame.host;
    let machine = host.machine;
    let answers = host.settable;
    let mut c = Cards::new("Devices");
    if host.pairing {
        c.row("Pairing is open", Some("It accepts one new device, then closes. The device's code is shown here for you to compare."), Some(ui::button("pair-off", "Cancel", BtnKind::Secondary, true, p, on(act, Do::Pair(false)))));
    } else {
        let live = host.sharing();
        c.row("Pair a device", Some(if live { "Open pairing for one new device." } else { "Shown while sharing is on" }), Some(ui::button("pair-on", "Pair a device…", BtnKind::Primary, live, p, on(act, Do::Pair(true)))));
    }

    c.heading("Paired devices");
    match &host.devices {
        None => c.row("Shown while the host is running", None, None),
        Some(devices) if devices.is_empty() => c.row("No device is paired yet", None, None),
        Some(devices) => {
            for (i, d) in devices.iter().enumerate() {
                let mut actions: Vec<AnyElement> = Vec::new();
                if d.connected {
                    actions.push(ui::button(&format!("drop-{i}"), "Disconnect", BtnKind::Secondary, true, p, on(act, Do::Disconnect)));
                }
                actions.push(ui::button_named(&format!("revoke-{i}"), "Revoke…", &format!("Revoke {}", d.name), BtnKind::Danger, true, p, on(act, Do::Revoke(d.fingerprint.clone()))));
                c.row(&d.name, Some(&device_state(d)), Some(div().flex().gap(px(8.0)).children(actions).into_any_element()));
                if d.permissions.is_some() {
                    c.add(permissions(d, machine, answers, act, p));
                }
                if let Some(at) = frame.extras.device.iter().position(|(fp, _)| *fp == d.fingerprint) {
                    c.add(frame.extras.device.swap_remove(at).1);
                }
            }
        }
    }
    c.add(div().pb(px(8.0)).child(ui::caption("A revoked device has to be paired again before it can connect.", p)).into_any_element());
    for card in std::mem::take(&mut frame.extras.devices) {
        c.push(card);
    }

    if host.clipboard.is_some() || host.files.is_some() {
        c.heading("Clipboard and files");
        if let Some(on_now) = host.clipboard {
            c.row("Share the clipboard with devices", Some("Text and pictures copied on either side can be pasted on the other"), Some(ui::switch("clipboard", "Share the clipboard with devices", on_now, answers, p, on_switch(act, Do::Clipboard))));
        }
        if let Some(on_now) = host.files {
            c.row("Receive files from devices", Some("Into Downloads, never over an existing file"), Some(ui::switch("files", "Receive files from devices", on_now, answers, p, on_switch(act, Do::Files))));
        }
    }

    if host.second_device.is_some() || host.lock_on_leave.is_some() || host.speakers.is_some() || host.notify.is_some() {
        c.heading("While a device is connected");
        if let Some(second) = host.second_device {
            let pick = {
                let act = act.clone();
                move |i: usize, window: &mut Window, cx: &mut App| {
                    act(Do::SecondDevice(i), window, cx);
                    window.refresh();
                }
            };
            let words = format!("While one device is using this {machine}. A device that watches or controls too sees the same screen; when the first leaves, the second's session ends with it");
            c.row("When a second device connects", Some(&words), Some(ui::choices("second-device", "When a second device connects", &["It takes over", "It watches", "It can control too"], second, answers, p, pick)));
        }
        if let Some(on_now) = host.lock_on_leave {
            let title = format!("Lock this {machine} when a device disconnects");
            let words = format!("The {machine} is kept awake while a device is connected, and locked once the last one leaves");
            c.row(&title, Some(&words), Some(ui::switch("lock", &title, on_now, answers, p, on_switch(act, Do::LockOnLeave))));
        }
        if let Some(on_now) = host.speakers {
            let title = format!("Silence this {machine}'s speakers while a device listens");
            let words = format!("The {machine}'s output is muted meanwhile; the sound still goes to the device");
            c.row(&title, Some(&words), Some(ui::switch("speakers", &title, on_now, answers, p, on_switch(act, Do::Speakers))));
        }
        if let Some(on_now) = host.notify {
            c.row("Tell me when a device connects", Some("A notification when a device connects, is paired, or is turned away"), Some(ui::switch("notify", "Tell me when a device connects", on_now, answers || host.notify_here, p, on_switch(act, Do::Notify))));
        }
    }
    for card in std::mem::take(&mut frame.extras.devices_end) {
        c.push(card);
    }

    if let Some(connections) = &host.connections {
        c.heading("Recent connections");
        match connections.as_slice() {
            _ if !answers => c.row("Shown while the host is running", None, None),
            [] => c.row("Nobody has connected yet", None, None),
            list => {
                for (title, words) in list.iter().take(10) {
                    c.row(title, Some(words), None);
                }
            }
        }
    }

    c.heading("Address and key");
    c.row("Address", Some(host.address.as_deref().unwrap_or("Shown while the host is running")), None);
    let key = host.fingerprint.as_ref().map(|fp| format!("{}\nA device shows the same fingerprint once it is paired", short_key(fp)));
    let copy_btn = host.fingerprint.as_ref().map(|_| ui::button("copy-fp", "Copy full key", BtnKind::Secondary, true, p, on(act, Do::CopyFingerprint)));
    c.row("Key fingerprint", Some(key.as_deref().unwrap_or("Shown while the host is running")), copy_btn);
    if let Some(relay) = &host.relay {
        c.push(crate::relay_card::draw(relay, host.settable, act, p));
    }
    c.done(p)
}

/// What one paired device may do: a switch for each, in an inset under its row.
fn permissions(d: &Device, machine: &str, enabled: bool, act: &Act, p: &Palette) -> AnyElement {
    let Some(perms) = d.permissions else { return div().into_any_element() };
    let line = |permit: Permit, label: String, on_now: bool| -> AnyElement {
        let name = format!("{} for {}", label.split(" (").next().unwrap_or(&label), d.name);
        let (act, fp) = (act.clone(), d.fingerprint.clone());
        let toggled = move |now: bool, window: &mut Window, cx: &mut App| act(Do::Permit(fp.clone(), permit, now), window, cx);
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(p.text).child(label))
            .child(ui::switch(&format!("{}-{}", permit.word(), d.fingerprint), &name, on_now, enabled, p, toggled))
            .into_any_element()
    };
    // "View only" is the opposite of the device's right to control this computer.
    ui::inset(
        vec![
            line(Permit::ViewOnly, format!("View only (it sees the screen but can't control this {machine})"), !perms.input),
            line(Permit::Clipboard, "Clipboard".into(), perms.clipboard),
            line(Permit::Files, "Files".into(), perms.files),
            line(Permit::Sound, "Sound".into(), perms.sound),
            line(Permit::Mic, "Microphone".into(), perms.mic),
            line(Permit::Camera, "Camera".into(), perms.camera),
        ],
        p,
    )
}

/// A paired device's state, under its name.
fn device_state(d: &Device) -> String {
    let state = match (d.connected, d.view_only) {
        (true, true) => "Connected now · view only",
        (true, false) => "Connected now",
        (false, true) => "View only",
        (false, false) => "Paired",
    };
    if d.joined { format!("{state} · joined") } else { state.to_owned() }
}

fn about(frame: &mut Frame, act: &Act, p: &Palette) -> Vec<AnyElement> {
    let host = frame.host;
    let mut c = Cards::new("About");
    c.row("remoteman host", Some(&host.about), None);
    c.row("Host", Some(&host.host_line), None);
    for (title, words) in std::mem::take(&mut frame.extras.about) {
        c.row(&title, words.as_deref(), None);
    }

    c.heading("Appearance");
    c.row("Theme", None, Some(look_dropdown(frame, 0, "Theme", &LOOK_THEMES, act, p)));
    c.row("Backdrop", Some("What shows behind the window: the desktop blurred, less of it, or nothing"), Some(look_dropdown(frame, 1, "Backdrop", &LOOK_BACKDROPS, act, p)));
    c.row("Accent colour", None, Some(look_dropdown(frame, 2, "Accent colour", &LOOK_ACCENTS, act, p)));

    // An app that updates itself says how; otherwise the host's updates, where it looks for them.
    if let Some(cards) = frame.extras.updates.take() {
        for card in cards {
            c.push(card);
        }
    } else if let Some(u) = &host.update {
        c.heading("Updates");
        update_notice(host, u, &mut c, act, p);
        let mut words = sentence(&u.words);
        if u.mode == "off" {
            words.push_str(" The host doesn't look for updates by itself.");
        }
        c.row(&format!("Version {}", u.version), Some(&words), Some(ui::button("check", "Check now", BtnKind::Secondary, !u.busy(), p, on(act, Do::CheckUpdates))));
        let auto = u.mode == "install";
        let about = if u.said {
            format!("Set by the host's command line (--updates {}).", u.mode)
        } else if !u.can_install {
            sentence(&u.why_not)
        } else {
            "When there is a new version and no device is connected. The host restarts for a minute or two while it installs.".to_owned()
        };
        let toggled = {
            let act = act.clone();
            move |now: bool, window: &mut Window, cx: &mut App| {
                if now != auto {
                    act(Do::AutoUpdate(now), window, cx);
                }
                window.refresh();
            }
        };
        c.row("Install updates by themselves", Some(&about), Some(ui::switch("auto-update", "Install updates by themselves", auto, !u.said && u.can_install, p, toggled)));
    }
    c.done(p)
}

/// A drop-down for one part of the window's look (`which`: theme, backdrop, accent).
fn look_dropdown(frame: &Frame, which: usize, name: &str, options: &[(&str, &str)], act: &Act, p: &Palette) -> AnyElement {
    let options: Vec<String> = options.iter().map(|o| o.1.to_owned()).collect();
    let id = format!("look-{which}");
    let open = frame.open_menu == Some(id.as_str());
    let on_open = {
        let (act, id) = (act.clone(), id.clone());
        move |now: bool, window: &mut Window, cx: &mut App| {
            act(Do::Menu(now.then(|| id.clone())), window, cx);
            window.refresh();
        }
    };
    let look = frame.look;
    let on_pick = {
        let act = act.clone();
        move |i: usize, window: &mut Window, cx: &mut App| {
            act(Do::Menu(None), window, cx);
            if i != look.0[which] {
                act(Do::Look(look.with(which, i)), window, cx);
            }
            window.refresh();
        }
    };
    ui::dropdown(&id, name, &options, look.0[which], true, open, p, on_open, on_pick)
}

/// The row that says a newer host is out, with Install (or why it can't be, or how it goes).
/// Nothing while there is nothing newer.
fn update_notice(host: &Host, u: &Update, c: &mut Cards, act: &Act, p: &Palette) {
    let Some(newer) = u.newer.as_deref() else { return };
    let machine = host.machine;
    let title = format!("remoteman host {newer} is available");
    let (words, button) = match u.state.as_str() {
        "downloading" => (format!("Downloading {newer}…"), None),
        "installing" => (format!("Installing {newer}: the host restarts, and this app closes and comes back in a minute or two."), None),
        _ if !u.can_install => (format!("This {machine} has {}. {}", u.version, sentence(&u.why_not)), None),
        "failed" => (format!("This {machine} has {}. {}", u.version, sentence(&u.words)), Some("Try again")),
        _ => (format!("This {machine} has {}, and installing gets {newer} from remoteman.ruxn.com. It takes a minute or two, while no device can connect.", u.version), Some("Install")),
    };
    let button = button.map(|text| ui::button("install", text, BtnKind::Primary, true, p, on(act, Do::Install)));
    c.row(&title, Some(&words), button);
}

// ---- The dialogs ----

fn dialog_button(id: &str, label: &str, kind: BtnKind, p: &Palette, act: &Act, what: Do) -> AnyElement {
    let press = drive::pressable(label, true, on(act, what));
    large_btn(SharedString::from(id.to_owned()), label, kind, true, p, move |e, w, cx| press(e, w, cx)).into_any_element()
}

fn draw_dialog(dialog: &Dialog, act: &Act, p: &Palette) -> AnyElement {
    match dialog {
        Dialog::Pair { name, code: shown, key } => {
            let name = if name.is_empty() { "a device" } else { name.as_str() };
            let shown = code(shown);
            drive::text(&shown);
            let mut body = vec![
                dialog_words(&format!("It shows {shown} if it is the device in front of you."), p),
                div()
                    .w_full()
                    .py(px(10.0))
                    .rounded(px(14.0))
                    .bg(p.well_bg)
                    .border_1()
                    .border_color(p.border)
                    .flex()
                    .justify_center()
                    .font_family(monospace_family())
                    .text_size(px(36.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(shown.clone())
                    .into_any_element(),
            ];
            if let Some(key) = key {
                body.push(ui::caption(&format!("Its key: {}", short_key(key)), p));
            }
            ui::dialog(
                &format!("Pair with {name}?"),
                body,
                vec![
                    dialog_button("pair-refuse", "Refuse", BtnKind::Secondary, p, act, Do::Answer(false)),
                    dialog_button("pair-accept", "Codes match", BtnKind::Primary, p, act, Do::Answer(true)),
                ],
                p,
            )
        }
        Dialog::Revoke { name } => ui::dialog(
            &format!("Revoke {name}?"),
            vec![dialog_words("It is disconnected if it is connected now, and has to be paired again before it can connect.", p)],
            vec![
                dialog_button("revoke-cancel", "Cancel", BtnKind::Secondary, p, act, Do::Revoked(false)),
                dialog_button("revoke-yes", "Revoke", BtnKind::Danger, p, act, Do::Revoked(true)),
            ],
            p,
        ),
        Dialog::Install { newer, device } => ui::dialog(
            &format!("Install remoteman host {newer} now?"),
            vec![dialog_words(&format!("{device} is connected. Installing disconnects it, and no device can connect for a minute or two while the host restarts."), p)],
            vec![
                dialog_button("install-no", "Not now", BtnKind::Secondary, p, act, Do::Installed(false)),
                dialog_button("install-yes", "Disconnect and install", BtnKind::Primary, p, act, Do::Installed(true)),
            ],
            p,
        ),
    }
}

/// A dialog's words.
pub fn dialog_words(text: &str, p: &Palette) -> AnyElement {
    for line in text.lines() {
        drive::text(line);
    }
    div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.subtext).child(text.to_string()).into_any_element()
}

/// A value shown on a row's right (not a control).
pub fn value(text: &str, p: &Palette) -> AnyElement {
    drive::text(text);
    div().text_size(px(13.0)).text_color(p.subtext).child(text.to_string()).into_any_element()
}
