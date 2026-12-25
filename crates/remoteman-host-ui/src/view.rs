//! The window's parts: the unified title bar, the three pages, the news line and the dialogs.
//! Each system's app wraps them with its own window chrome and frame.

use gpui::{AnyElement, App, ClickEvent, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px};
use remoteman_ui::app_window as ui;
use remoteman_ui::components::{BtnKind, large_btn, pill_badge};
use remoteman_ui::shell::{self, TabItem, TitleBarChrome};
use remoteman_ui::theme::monospace_family;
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

    /// Something else in the card: an inset under a row, a caption, or a custom row.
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

/// What only one system's app has, put in fixed places on the pages.
#[derive(Default)]
pub struct Extras {
    /// Overview (`Page::Sharing`): cards after Access.
    pub sharing: Vec<Card>,
    /// Devices: under a paired device's row, by its fingerprint (what it may do).
    pub device: Vec<(String, AnyElement)>,
    /// Devices: cards after Paired Devices.
    pub devices: Vec<Card>,
    /// Devices: cards before Recent Activity.
    pub devices_end: Vec<Card>,
    /// Settings (`Page::About`): rows under the host's About section.
    pub about: Vec<(String, Option<String>)>,
    /// Settings (`Page::About`): updates cards, in place of the host's own.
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

/// The unified 52px title bar: live host status pill on the left, page tabs centered, empty right.
pub fn title_bar(frame: &Frame, act: &Act, chrome: &TitleBarChrome, p: &Palette) -> Div {
    let tab = |page: Page, label: &str| TabItem::new(page.tag(), label, frame.page == page, on(act, Do::Page(page)));
    let tabs = vec![
        tab(Page::Sharing, "Overview"),
        tab(Page::Devices, "Devices"),
        tab(Page::About, "Settings"),
    ];
    shell::title_bar(Some(state_pill(frame.host, p)), tabs, Vec::new(), chrome, p)
}

/// The active page, centered and scrollable under the title bar.
pub fn body(frame: &mut Frame, act: &Act, p: &Palette) -> AnyElement {
    let extras = std::mem::take(&mut frame.extras.sharing);
    let parts = match frame.page {
        Page::Sharing => overview(frame.host, extras, act, p),
        Page::Devices => devices(frame, act, p),
        Page::About => settings(frame, act, p),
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
                .gap(px(16.0))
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

/// The host's state in a word or two, shown in the title bar and overview masthead.
pub fn state_pill(host: &Host, p: &Palette) -> AnyElement {
    let (fg, bg, words) = match &host.reach {
        Reach::Asking => (p.muted, p.surface0, "Asking host…"),
        Reach::Down { pill, .. } => (p.red, p.red_bg, pill.as_str()),
        Reach::Paused => (p.amber, p.amber_bg, "Paused"),
        Reach::Sharing if host.connected => (p.green, p.green_bg, "Connected"),
        Reach::Sharing => (p.green, p.green_bg, "Sharing on"),
    };
    drive::text(words);
    pill_badge(words, fg, bg, true).flex_shrink_0().whitespace_nowrap().into_any_element()
}

// ---- Shared layout helpers ----

fn masthead(title: &str, badge: Option<AnyElement>, subtitle: &str, action: Option<AnyElement>, p: &Palette) -> AnyElement {
    drive::text(title);
    let mut title_row = div().flex().items_center().gap(px(10.0)).min_w_0().child(
        div()
            .min_w_0()
            .truncate()
            .text_size(px(26.0))
            .line_height(px(30.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text)
            .child(title.to_string()),
    );
    if let Some(badge) = badge {
        title_row = title_row.child(badge);
    }
    let mut left = div().flex_1().min_w_0().flex().flex_col().gap(px(4.0)).child(title_row);
    if !subtitle.is_empty() {
        drive::text(subtitle);
        left = left.child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(13.0))
                .line_height(px(18.0))
                .text_color(p.muted)
                .child(subtitle.to_string()),
        );
    }
    div()
        .w_full()
        .pt(px(4.0))
        .pb(px(2.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(left)
        .children(action.map(|a| div().flex_shrink_0().flex().items_center().gap(px(8.0)).child(a)))
        .into_any_element()
}

fn pair_masthead_btn(host: &Host, act: &Act, p: &Palette, show_disabled: bool) -> Option<AnyElement> {
    if host.pairing {
        let press = drive::pressable("Cancel Pairing", true, on(act, Do::Pair(false)));
        Some(large_btn("pair-off", "Cancel Pairing", BtnKind::Secondary, true, p, move |e, w, cx| press(e, w, cx)).into_any_element())
    } else if host.sharing() || show_disabled {
        let enabled = host.sharing();
        let press = drive::pressable("Pair a Device…", enabled, on(act, Do::Pair(true)));
        Some(large_btn("pair-on", "Pair a Device…", BtnKind::Primary, enabled, p, move |e, w, cx| press(e, w, cx)).into_any_element())
    } else {
        None
    }
}

/// Separate alert card shown when a newer host version is available.
fn update_banner(host: &Host, u: &Update, act: &Act, p: &Palette) -> Option<AnyElement> {
    let newer = u.newer.as_deref()?;
    let machine = host.machine;
    let title = format!("Update available · {newer}");
    let (words, button) = match u.state.as_str() {
        "downloading" => (format!("Downloading version {newer} for this {machine}…"), None),
        "installing" => (format!("Installing version {newer}. The host restarts in a moment."), None),
        _ if !u.can_install => (format!("Version {} installed. {}", u.version, sentence(&u.why_not)), None),
        "failed" => (format!("Version {} installed. {}", u.version, sentence(&u.words)), Some("Try Again")),
        _ => (format!("Version {newer} is ready to install on this {machine}."), Some("Install")),
    };
    drive::text(&title);
    drive::text(&words);
    let action = button.map(|label| ui::button("install", label, BtnKind::Primary, true, p, on(act, Do::Install)));
    let card = div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .rounded(px(18.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.accent)
        .px(px(18.0))
        .py(px(13.0))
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
                .gap(px(2.0))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title))
                .child(div().text_size(px(12.5)).line_height(px(17.0)).text_color(p.muted).child(words)),
        )
        .children(action.map(|a| div().flex_shrink_0().child(a)));
    Some(card.into_any_element())
}

/// Compact key preview for inline summaries (`c41e…36aa`).
fn compact_key(fingerprint: &str) -> String {
    let chars: Vec<char> = fingerprint.chars().collect();
    if chars.len() <= 10 {
        return fingerprint.to_lowercase();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{}…{}", head.to_lowercase(), tail.to_lowercase())
}

fn primary_address(address: &str) -> &str {
    address.split("  ·  ").next().unwrap_or(address).trim()
}

fn address_and_key_summary(host: &Host) -> String {
    let mut parts = Vec::new();
    if let Some(addr) = host.address.as_deref().filter(|s| !s.is_empty()) {
        parts.push(addr.to_owned());
    }
    if let Some(fp) = host.fingerprint.as_deref().filter(|s| !s.is_empty()) {
        parts.push(compact_key(fp));
    }
    parts.join(" · ")
}

// ---- Overview (`Page::Sharing`) ----

fn overview(host: &Host, extras: Vec<Card>, act: &Act, p: &Palette) -> Vec<AnyElement> {
    let machine = host.machine;
    let host_name = if host.name.trim().is_empty() { format!("This {machine}") } else { host.name.clone() };
    let subtitle = match host.address.as_deref().filter(|s| !s.is_empty()) {
        Some(addr) => format!("This {machine} · {}", primary_address(addr)),
        None => format!("This {machine}"),
    };
    let mut parts = vec![masthead(&host_name, Some(state_pill(host, p)), &subtitle, pair_masthead_btn(host, act, p, false), p)];

    if let Some(u) = &host.update
        && let Some(banner) = update_banner(host, u, act, p)
    {
        parts.push(banner);
    }

    if let Reach::Down { title, words, .. } = &host.reach {
        let mut offline = Card::new(Some("Host Offline"));
        offline.row(title, Some(words), None);
        parts.push(offline.draw(p));
    } else if host.connected {
        let mut session = Card::new(Some("Active Session"));
        let (title, summary) = match &host.status {
            Some((t, lines)) => (t.as_str(), (!lines.is_empty()).then(|| lines.join(" · "))),
            None => ("Device connected", None),
        };
        let mut buttons: Vec<AnyElement> = Vec::new();
        if host.can_send_file {
            buttons.push(ui::button("send", "Send a File…", BtnKind::Secondary, true, p, on(act, Do::SendFile)));
        }
        buttons.push(ui::button("drop", "Disconnect", BtnKind::Secondary, true, p, on(act, Do::Disconnect)));
        session.row(title, summary.as_deref(), Some(div().flex().items_center().gap(px(8.0)).children(buttons).into_any_element()));
        parts.push(session.draw(p));
    }

    let mut access = Card::new(Some("Access"));
    let on_now = host.sharing();
    let share_label = format!("Share this {machine}");
    let share_words = match &host.reach {
        Reach::Asking => "Checking host status…".to_owned(),
        Reach::Sharing => format!("Allow paired devices to view and control this {machine}."),
        Reach::Paused | Reach::Down { .. } => "Sharing is off. No device can connect.".to_owned(),
    };
    let can_switch = match &host.reach {
        Reach::Asking => false,
        Reach::Down { startable, .. } => *startable,
        Reach::Paused | Reach::Sharing => true,
    };
    access.row(&share_label, Some(&share_words), Some(ui::switch("share", &share_label, on_now, can_switch, p, on_switch(act, Do::Share))));

    let addr_key = address_and_key_summary(host);
    if !addr_key.is_empty() {
        let copy_btn = host.fingerprint.as_ref().map(|_| ui::button("copy-fp", "Copy Key", BtnKind::Secondary, true, p, on(act, Do::CopyFingerprint)));
        access.row("Address & Key", Some(&addr_key), copy_btn);
    }
    parts.push(access.draw(p));

    for card in extras {
        parts.push(card.draw(p));
    }
    parts
}

// ---- Devices (`Page::Devices`) ----

fn devices_summary(host: &Host) -> String {
    match &host.devices {
        None => "Shown while the host is running".to_owned(),
        Some(list) if list.is_empty() => "No devices paired".to_owned(),
        Some(list) => {
            let connected = list.iter().filter(|d| d.connected).count();
            if connected > 0 {
                format!("{} paired · {connected} connected", list.len())
            } else {
                format!("{} paired", list.len())
            }
        }
    }
}

fn device_row(i: usize, d: &Device, first: bool, act: &Act, p: &Palette) -> AnyElement {
    let state = device_state(d);
    drive::text(&d.name);
    drive::text(&state);
    let dot_color = if d.connected { p.live } else { p.muted };
    let mut actions: Vec<AnyElement> = Vec::new();
    if d.connected {
        actions.push(ui::button(&format!("drop-{i}"), "Disconnect", BtnKind::Secondary, true, p, on(act, Do::Disconnect)));
    }
    actions.push(ui::button_named(&format!("revoke-{i}"), "Revoke…", &format!("Revoke {}", d.name), BtnKind::Danger, true, p, on(act, Do::Revoke(d.fingerprint.clone()))));
    let mut row = div()
        .w_full()
        .min_h(px(52.0))
        .py(px(10.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(div().size(px(8.0)).flex_shrink_0().rounded_full().bg(dot_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(d.name.clone()))
                        .child(div().text_size(px(12.5)).line_height(px(17.0)).text_color(p.muted).child(state)),
                ),
        )
        .child(div().flex_shrink_0().flex().items_center().gap(px(8.0)).children(actions));
    if !first {
        row = row.border_t_1().border_color(p.rule);
    }
    row.into_any_element()
}

fn devices(frame: &mut Frame, act: &Act, p: &Palette) -> Vec<AnyElement> {
    let host = frame.host;
    let machine = host.machine;
    let answers = host.settable;
    let mut parts = vec![masthead("Devices", None, &devices_summary(host), pair_masthead_btn(host, act, p, true), p)];

    let mut paired = Card::new(Some("Paired Devices"));
    match &host.devices {
        None => {
            paired.row("Shown while the host is running", None, None);
        }
        Some(list) if list.is_empty() => {
            paired.row("No device is paired yet", Some("Pair a device to let it connect to this computer."), None);
        }
        Some(list) => {
            for (i, d) in list.iter().enumerate() {
                paired.add(device_row(i, d, i == 0, act, p));
                if d.permissions.is_some() {
                    paired.add(permissions(d, answers, act, p));
                }
                if let Some(at) = frame.extras.device.iter().position(|(fp, _)| *fp == d.fingerprint) {
                    paired.add(frame.extras.device.swap_remove(at).1);
                }
            }
        }
    }
    paired.add(div().pt(px(2.0)).pb(px(10.0)).child(ui::caption("Revoked devices must be paired again before they can connect.", p)).into_any_element());
    parts.push(paired.draw(p));

    for card in std::mem::take(&mut frame.extras.devices) {
        parts.push(card.draw(p));
    }

    let has_rules = host.clipboard.is_some()
        || host.files.is_some()
        || host.second_device.is_some()
        || host.lock_on_leave.is_some()
        || host.speakers.is_some()
        || host.notify.is_some();
    if has_rules {
        let mut rules = Card::new(Some("Session Rules"));
        if let Some(on_now) = host.clipboard {
            rules.row("Share clipboard", Some("Copy and paste text and images between devices."), Some(ui::switch("clipboard", "Share clipboard", on_now, answers, p, on_switch(act, Do::Clipboard))));
        }
        if let Some(on_now) = host.files {
            rules.row("Receive files", Some("Save incoming files to Downloads without overwriting."), Some(ui::switch("files", "Receive files", on_now, answers, p, on_switch(act, Do::Files))));
        }
        if let Some(second) = host.second_device {
            let pick = {
                let act = act.clone();
                move |i: usize, window: &mut Window, cx: &mut App| {
                    act(Do::SecondDevice(i), window, cx);
                    window.refresh();
                }
            };
            let words = format!("Behavior when another device joins an active {machine} session.");
            rules.row("Second device", Some(&words), Some(ui::choices("second-device", "Second device", &["Take over", "Watch", "Control"], second, answers, p, pick)));
        }
        if let Some(on_now) = host.lock_on_leave {
            let title = format!("Lock {machine} on disconnect");
            let words = "Keep awake while connected, then lock when the last device leaves.";
            rules.row(&title, Some(words), Some(ui::switch("lock", &title, on_now, answers, p, on_switch(act, Do::LockOnLeave))));
        }
        if let Some(on_now) = host.speakers {
            let title = "Mute local speakers".to_owned();
            let words = format!("Silence this {machine} while streaming audio to a device.");
            rules.row(&title, Some(&words), Some(ui::switch("speakers", &title, on_now, answers, p, on_switch(act, Do::Speakers))));
        }
        if let Some(on_now) = host.notify {
            rules.row("Connection alerts", Some("Notify when a device connects, pairs, or is declined."), Some(ui::switch("notify", "Connection alerts", on_now, answers || host.notify_here, p, on_switch(act, Do::Notify))));
        }
        parts.push(rules.draw(p));
    }

    for card in std::mem::take(&mut frame.extras.devices_end) {
        parts.push(card.draw(p));
    }

    if let Some(connections) = &host.connections {
        let mut activity = Card::new(Some("Recent Activity"));
        match connections.as_slice() {
            _ if !answers => {
                activity.row("Shown while the host is running", None, None);
            }
            [] => {
                activity.row("No connections yet", None, None);
            }
            list => {
                for (title, words) in list.iter().take(10) {
                    activity.row(title, Some(words), None);
                }
            }
        }
        parts.push(activity.draw(p));
    }

    let mut network = Card::new(Some("Network"));
    network.row("Address", Some(host.address.as_deref().unwrap_or("Shown while the host is running")), None);
    let key = host.fingerprint.as_ref().map(|fp| short_key(fp));
    let copy_btn = host.fingerprint.as_ref().map(|_| ui::button("copy-fp", "Copy Key", BtnKind::Secondary, true, p, on(act, Do::CopyFingerprint)));
    network.row("Key Fingerprint", Some(key.as_deref().unwrap_or("Shown while the host is running")), copy_btn);
    parts.push(network.draw(p));

    if let Some(relay) = &host.relay {
        parts.push(crate::relay_card::draw(relay, host.settable, act, p).draw(p));
    }
    parts
}

/// Compact 2-column grid of per-device permission toggles inside an inset well.
fn permissions(d: &Device, enabled: bool, act: &Act, p: &Palette) -> AnyElement {
    let Some(perms) = d.permissions else { return div().into_any_element() };
    let cell = |permit: Permit, label: &str, on_now: bool| -> AnyElement {
        let name = format!("{label} for {}", d.name);
        let (act, fp) = (act.clone(), d.fingerprint.clone());
        let toggled = move |now: bool, window: &mut Window, cx: &mut App| act(Do::Permit(fp.clone(), permit, now), window, cx);
        div()
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(p.text).child(label.to_owned()))
            .child(ui::switch(&format!("{}-{}", permit.word(), d.fingerprint), &name, on_now, enabled, p, toggled))
            .into_any_element()
    };
    let grid = div()
        .w_full()
        .grid()
        .grid_cols(2)
        .gap_x(px(20.0))
        .gap_y(px(8.0))
        .children([
            cell(Permit::ViewOnly, "View only", !perms.input),
            cell(Permit::Clipboard, "Clipboard", perms.clipboard),
            cell(Permit::Files, "Files", perms.files),
            cell(Permit::Sound, "Sound", perms.sound),
            cell(Permit::Mic, "Microphone", perms.mic),
            cell(Permit::Camera, "Camera", perms.camera),
        ]);
    ui::inset(vec![grid.into_any_element()], p)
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

// ---- Settings (`Page::About`) ----

fn look_choices(frame: &Frame, which: usize, name: &str, options: &[&str], act: &Act, p: &Palette) -> AnyElement {
    let look = frame.look;
    let pick = {
        let act = act.clone();
        move |i: usize, window: &mut Window, cx: &mut App| {
            if i != look.0[which] {
                act(Do::Look(look.with(which, i)), window, cx);
            }
            window.refresh();
        }
    };
    ui::choices(&format!("look-{which}"), name, options, look.0[which], true, p, pick)
}

fn settings(frame: &mut Frame, act: &Act, p: &Palette) -> Vec<AnyElement> {
    let host = frame.host;
    let mut parts = vec![masthead("Settings", None, "Appearance, updates, and host information.", None, p)];

    let mut appearance = Card::new(Some("Appearance"));
    appearance.row("Theme", None, Some(look_choices(frame, 0, "Theme", &["System", "Light", "Dark"], act, p)));
    appearance.row("Backdrop", Some("Desktop translucency behind the window."), Some(look_choices(frame, 1, "Backdrop", &["Frosted Glass", "Subtle", "Solid"], act, p)));
    appearance.row("Accent", None, Some(look_choices(frame, 2, "Accent", &["Blue", "Mauve", "Lavender"], act, p)));
    parts.push(appearance.draw(p));

    if let Some(cards) = frame.extras.updates.take() {
        for card in cards {
            parts.push(card.draw(p));
        }
    } else if let Some(u) = &host.update {
        if let Some(banner) = update_banner(host, u, act, p) {
            parts.push(banner);
        }
        let mut updates = Card::new(Some("Updates"));
        let mut words = sentence(&u.words);
        if u.mode == "off" {
            words.push_str(" Automatic checks are off.");
        }
        updates.row(&format!("Version {}", u.version), Some(&words), Some(ui::button("check", "Check Now", BtnKind::Secondary, !u.busy(), p, on(act, Do::CheckUpdates))));
        let auto = u.mode == "install";
        let about = if u.said {
            format!("Set by command line (--updates {}).", u.mode)
        } else if !u.can_install {
            sentence(&u.why_not)
        } else {
            "Install new versions automatically when no device is connected.".to_owned()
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
        updates.row("Install Automatically", Some(&about), Some(ui::switch("auto-update", "Install Automatically", auto, !u.said && u.can_install, p, toggled)));
        parts.push(updates.draw(p));
    }

    let mut about = Card::new(Some("About"));
    about.row("RemoteMan Host", Some(&host.about), None);
    about.row("Daemon Status", Some(&host.host_line), None);
    for (title, words) in std::mem::take(&mut frame.extras.about) {
        about.row(&title, words.as_deref(), None);
    }
    parts.push(about.draw(p));
    parts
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
