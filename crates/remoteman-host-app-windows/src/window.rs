//! The window: the titlebar, the sidebar (Sharing, Devices, About), the page, a line of news in
//! the corner, and the dialogs (the pairing question, Revoke…, installing an update while a device
//! is connected). Drawn with remoteman-ui's parts in Guesthouse's look, with the design's words
//! (docs/design/windows/Host*.dc.html).
//!
//! What it shows is the app's state (app.rs); what the owner does goes back as an `AppMessage`.

use gpui::{AnyElement, Context, FontWeight, InteractiveElement, IntoElement, StatefulInteractiveElement, ParentElement, Render, Styled, Window, div, px};
use remoteman_ui::app_window as ui;
use remoteman_ui::components::{BtnKind, copy_line, pill_badge};
use remoteman_ui::{Palette, drive, text_input};

use crate::app::{AppMessage, HostApp, Page};
use crate::host::{self, Device, Pending, Status, Unreached};

/// The rows of a page, gathered into cards: a heading starts a new card.
struct Cards<'a> {
    p: &'a Palette,
    parts: Vec<AnyElement>,
    heading: Option<String>,
    rows: Vec<AnyElement>,
}

impl<'a> Cards<'a> {
    fn new(title: &str, p: &'a Palette) -> Self {
        Cards { p, parts: vec![ui::page_title(title, p)], heading: None, rows: Vec::new() }
    }

    fn row(&mut self, title: &str, words: Option<&str>, right: Option<AnyElement>) {
        let first = self.rows.is_empty() && self.heading.is_none();
        self.rows.push(ui::row(title, words, right, first, self.p));
    }

    /// Something else in the card: an inset, a caption.
    fn add(&mut self, element: AnyElement) {
        self.rows.push(element);
    }

    fn heading(&mut self, heading: &str) {
        self.flush();
        self.heading = Some(heading.to_string());
    }

    fn flush(&mut self) {
        if !self.rows.is_empty() || self.heading.is_some() {
            let rows = std::mem::take(&mut self.rows);
            self.parts.push(ui::section(self.heading.take().as_deref(), rows, self.p));
        }
    }

    fn done(mut self) -> Vec<AnyElement> {
        self.flush();
        self.parts
    }
}

impl Render for HostApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drive::begin_frame();
        let p = self.palette(window);
        let titlebar = ui::titlebar("remoteman host", window.is_maximized(), &p);

        let nav = |page: Page, label: &str, cx: &Context<Self>| {
            ui::nav_item(page.tag(), label, self.page == page, &p, HostApp::on(cx, AppMessage::Page(page))).into_any_element()
        };
        let mut side = vec![nav(Page::Sharing, "Sharing", cx), nav(Page::Devices, "Devices", cx), nav(Page::About, "About", cx)];
        side.push(div().flex_1().into_any_element());
        side.push(div().px(px(8.0)).pb(px(4.0)).child(self.state_pill(&p)).into_any_element());
        let sidebar = ui::sidebar(side, &p);

        let s = self.status.as_ref().ok().cloned();
        let parts = match self.page {
            Page::Sharing => self.sharing(s.as_ref(), &p, cx),
            Page::Devices => self.devices(s.as_ref(), &p, cx),
            Page::About => self.about(s.as_ref(), &p, cx),
        };
        let page = div()
            .id("page")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(p.main_bg)
            .overflow_y_scroll()
            .child(div().w_full().max_w(px(880.0)).px(px(28.0)).pt(px(18.0)).pb(px(28.0)).flex().flex_col().gap(px(14.0)).children(parts));

        // No background of its own: the sidebar and the page paint theirs over the backdrop (two
        // translucent layers stacked would hide its blur).
        let mut root = div()
            .size_full()
            .relative()
            .text_color(p.text)
            .flex()
            .flex_col()
            .child(titlebar)
            .child(div().flex_1().min_h_0().flex().child(sidebar).child(page));
        if let Some(news) = &self.news {
            root = root.child(ui::toast(news, &p, HostApp::on(cx, AppMessage::NewsClosed)));
        }
        // One dialog at a time: the pairing question goes first. Hiding the window with it open
        // doesn't answer it (it is asked again in the next window, until the host's minute is up).
        if let Some(pending) = &self.asking {
            root = root.child(pair_dialog(pending, &p, cx));
        } else if let Some(device) = &self.revoking {
            root = root.child(self.revoke_dialog(device, &p, cx));
        } else if let Some((newer, device)) = &self.installing {
            root = root.child(install_dialog(newer, device, &p, cx));
        }
        drive::end_frame();
        root
    }
}

// ---- The pages ----

impl HostApp {
    /// The state in a word or two, at the bottom of the sidebar.
    fn state_pill(&self, p: &Palette) -> AnyElement {
        let (fg, bg, words) = match &self.status {
            Err(_) => (p.red, p.red_bg, "Host not running"),
            Ok(s) if s.paused => (p.amber, p.amber_bg, "Paused"),
            Ok(s) if s.client.is_some() => (p.green, p.green_bg, "Device connected"),
            Ok(_) => (p.green, p.green_bg, "Sharing on"),
        };
        pill_badge(words, fg, bg, true).into_any_element()
    }

    fn sharing(&self, s: Option<&Status>, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut c = Cards::new("Sharing", p);
        let Some(s) = s else {
            match self.status {
                Err(Unreached::Refused) => c.row("Sharing couldn't be read", Some("The host (remoteman-host.exe) is running but didn't let this app ask it how it stands, so nothing here can be shown or changed."), None),
                _ => c.row("Sharing couldn't start", Some("The host (remoteman-host.exe) isn't running, so devices can't connect. It runs as the service \"remoteman host\", which starts with Windows; start it in Services, or restart the PC, and this page follows."), None),
            }
            return c.done();
        };
        if let Some(u) = &s.update {
            self.update_notice(u, &mut c, p, cx);
        }
        let pc = self.pc();
        let on = !s.paused;
        let words = if on { format!("Sharing {pc}. Paired devices can connect while it is on.") } else { "Off: no device can connect.".to_string() };
        c.row("Share this PC", Some(&words), Some(ui::switch("share", "Share this PC", on, true, p, HostApp::on_switch(cx, AppMessage::Share))));
        let (state, lines) = s.words(&pc);
        let mut buttons: Vec<AnyElement> = Vec::new();
        if s.client.is_some() {
            if s.files {
                buttons.push(ui::button("send", "Send a file…", BtnKind::Secondary, true, p, HostApp::on(cx, AppMessage::SendFile)));
            }
            buttons.push(ui::button("drop", "Disconnect", BtnKind::Secondary, true, p, tell(cx, "drop")));
        }
        let right = (!buttons.is_empty()).then(|| div().flex().gap(px(8.0)).children(buttons).into_any_element());
        c.row(&state, Some(&lines.join("\n")), right);
        if on {
            if s.pairing {
                c.row("Pairing is open", Some("It accepts one new device, then closes. You are asked here before it is let in."), Some(ui::button("pair-off", "Cancel", BtnKind::Secondary, true, p, tell(cx, "pair off"))));
            } else {
                c.row("Pair a device", Some("On the device, choose Pair a computer and pick this PC, or enter its address. You compare a six-digit code here."), Some(ui::button("pair-on", "Pair a device…", BtnKind::Primary, true, p, tell(cx, "pair on"))));
            }
        }
        c.heading("Getting in");
        c.row(
            "Locked, or nobody signed in",
            Some("The host runs from the moment Windows starts. A paired device that comes while this PC is locked, or before anyone has signed in, is asked for the password or PIN, which the host types into Windows' own screen; it locks again when the device leaves."),
            Some(value("On", p)),
        );
        c.heading("Picture");
        c.row("Encoder", Some("On the graphics card: AV1 10-bit and HEVC 10-bit; HEVC 4:4:4 and HDR where the card's NVENC has them"), Some(value("Automatic", p)));
        c.done()
    }

    fn devices(&self, s: Option<&Status>, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut c = Cards::new("Devices", p);
        let live = s.is_some_and(|s| !s.paused);
        if s.is_some_and(|s| s.pairing) {
            c.row("Pairing is open", Some("It accepts one new device, then closes. The device's code is shown here for you to compare."), Some(ui::button("pair-off", "Cancel", BtnKind::Secondary, true, p, tell(cx, "pair off"))));
        } else {
            c.row("Pair a device", Some(if live { "Open pairing for one new device." } else { "Shown while sharing is on" }), Some(ui::button("pair-on", "Pair a device…", BtnKind::Primary, live, p, tell(cx, "pair on"))));
        }

        c.heading("Paired devices");
        match s {
            None => c.row("Shown while the host is running", None, None),
            Some(s) if s.devices.is_empty() => c.row("No device is paired yet", None, None),
            Some(s) => {
                for (i, d) in s.devices.iter().enumerate() {
                    let mut actions: Vec<AnyElement> = Vec::new();
                    if d.connected {
                        actions.push(ui::button(&format!("drop-{i}"), "Disconnect", BtnKind::Secondary, true, p, tell(cx, "drop")));
                    }
                    actions.push(ui::button_named(&format!("revoke-{i}"), "Revoke…", &format!("Revoke {}", d.name), BtnKind::Danger, true, p, HostApp::on(cx, AppMessage::Revoke(d.clone()))));
                    let state = if !d.permissions.input { "View only" } else if d.connected { "Connected now" } else { "Paired" };
                    let state = if d.connected && !d.permissions.input { "Connected now · view only".to_string() } else { state.to_string() };
                    let state = if d.joined { format!("{state} · joined") } else { state };
                    c.row(&d.name, Some(&state), Some(div().flex().gap(px(8.0)).children(actions).into_any_element()));
                    c.add(permissions(d, p, cx));
                }
            }
        }
        c.add(div().pb(px(8.0)).child(ui::caption("A revoked device has to be paired again before it can connect.", p)).into_any_element());

        c.heading("Security");
        let on = s.is_some_and(|s| s.second_factor.is_some());
        c.row(
            "Ask for a code from an authenticator app",
            Some("Besides its key, a paired device has to give the six-digit code from an app such as Microsoft Authenticator or Google Authenticator"),
            Some(ui::switch("second-factor", "Ask for a code from an authenticator app", on || self.second_factor.is_some(), s.is_some(), p, HostApp::on_switch(cx, AppMessage::SecondFactor))),
        );
        if self.second_factor.is_some() {
            c.add(self.second_factor_card(p, cx));
        }
        if let Some(remembered) = s.and_then(|s| s.second_factor) {
            let words = if remembered == 0 { "No device has been told not to ask again".to_string() } else { format!("{remembered} device(s) are not asked for a code for 30 days") };
            c.row("Forget remembered devices", Some(&words), Some(ui::button("forget", "Forget", BtnKind::Secondary, remembered > 0, p, tell(cx, "second-factor forget"))));
        }

        c.heading("Clipboard and files");
        c.row(
            "Share the clipboard with devices",
            Some("Text and pictures copied on either side can be pasted on the other"),
            Some(ui::switch("clipboard", "Share the clipboard with devices", s.is_some_and(|s| s.clipboard), s.is_some(), p, HostApp::on_switch(cx, AppMessage::Clipboard))),
        );
        c.row(
            "Receive files from devices",
            Some("Into Downloads, never over an existing file"),
            Some(ui::switch("files", "Receive files from devices", s.is_some_and(|s| s.files), s.is_some(), p, HostApp::on_switch(cx, AppMessage::Files))),
        );

        c.heading("While a device is connected");
        let second = match s.map(|s| s.second_device.as_str()) {
            Some("watch") => 1,
            Some("control") => 2,
            _ => 0,
        };
        let pick = {
            let app = cx.entity().downgrade();
            move |i: usize, window: &mut Window, cx: &mut gpui::App| {
                let _ = app.update(cx, |app, cx| app.update(AppMessage::SecondDevice(i), window, cx));
            }
        };
        c.row(
            "When a second device connects",
            Some("While one device is using this PC. A device that watches or controls too sees the same screen; when the first leaves, the second's session ends with it"),
            Some(ui::choices("second-device", "When a second device connects", &["It takes over", "It watches", "It can control too"], second, s.is_some(), p, pick)),
        );
        c.row(
            "Lock this PC when a device disconnects",
            Some("The PC is kept awake while a device is connected, and locked once the last one leaves"),
            Some(ui::switch("lock", "Lock this PC when a device disconnects", s.is_some_and(|s| s.lock_on_leave), s.is_some(), p, HostApp::on_switch(cx, AppMessage::LockOnLeave))),
        );
        c.row(
            "Silence this PC's speakers while a device listens",
            Some("The PC's output is muted meanwhile; the sound still goes to the device"),
            Some(ui::switch("speakers", "Silence this PC's speakers while a device listens", s.is_some_and(|s| s.speakers_follow), s.is_some(), p, HostApp::on_switch(cx, AppMessage::Speakers))),
        );
        c.row(
            "Tell me when a device connects",
            Some("A notification when a device connects, is paired, or is turned away"),
            Some(ui::switch("notify", "Tell me when a device connects", s.is_some_and(|s| s.notify), s.is_some(), p, HostApp::on_switch(cx, AppMessage::Notify))),
        );

        c.heading("Recent connections");
        match s {
            Some(s) if !s.connections.is_empty() => {
                for conn in s.connections.iter().rev().take(10) {
                    let detail = if conn.reason.is_empty() { format!("{} · {}", conn.when(), conn.address) } else { format!("{} · {} · {}", conn.when(), conn.address, conn.reason) };
                    c.row(&conn.words(), Some(&detail), None);
                }
            }
            Some(_) => c.row("Nobody has connected yet", None, None),
            None => c.row("Shown while the host is running", None, None),
        }

        c.heading("Address and key");
        let reach = s.map(|s| crate::system::reach(&s.address));
        c.row("Address", Some(reach.as_deref().unwrap_or("Shown while the host is running")), None);
        let key = s.map(|s| format!("{}\nA device shows the same fingerprint once it is paired", host::short_key(&s.fingerprint)));
        c.row("Key fingerprint", Some(key.as_deref().unwrap_or("Shown while the host is running")), None);
        c.done()
    }

    fn about(&self, s: Option<&Status>, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut c = Cards::new("About", p);
        c.row("remoteman host", Some("This app shows and changes what the host on this PC does. The host (remoteman-host.exe) runs on its own: closing this window, or quitting, leaves it sharing as it is."), None);
        let host = match (s, &self.status) {
            (Some(s), _) => format!("Running, listening on {}", s.address),
            (None, Err(Unreached::Refused)) => format!("Running on port {}, but its pipe refused this user", self.port),
            (None, _) => format!("Not running (nothing answers on port {})", self.port),
        };
        c.row("Host", Some(&host), None);
        c.row(
            "Microphone of a device",
            Some(if s.is_some_and(|s| s.microphone) { "Played into Steam Streaming Microphone" } else { "Needs Steam's Streaming Microphone, which isn't installed" }),
            None,
        );
        // A host that doesn't look for updates (or one from before them) says nothing of them.
        let Some(u) = s.and_then(|s| s.update.as_ref()) else { return c.done() };
        c.heading("Updates");
        self.update_notice(u, &mut c, p, cx);
        let mut words = sentence(&u.words);
        if u.mode == "off" {
            words.push_str(" The host doesn't look for updates by itself.");
        }
        c.row(&format!("Version {}", u.version), Some(&words), Some(ui::button("check", "Check now", BtnKind::Secondary, !u.busy(), p, tell(cx, "update check"))));
        let auto = u.mode == "install";
        let about = if u.said {
            format!("Set by the host's command line (--updates {}).", u.mode)
        } else if !u.can_install {
            sentence(&u.why_not)
        } else {
            "When there is a new version and no device is connected. The host restarts for a minute or two while it installs.".to_string()
        };
        let toggled = {
            let app = cx.entity().downgrade();
            move |now: bool, window: &mut Window, cx: &mut gpui::App| {
                if now != auto {
                    let words = format!("set updates {}", if now { "install" } else { "check" });
                    let _ = app.update(cx, |app, cx| app.update(AppMessage::Tell(words), window, cx));
                }
            }
        };
        c.row("Install updates by themselves", Some(&about), Some(ui::switch("auto-update", "Install updates by themselves", auto, !u.said && u.can_install, p, toggled)));
        c.done()
    }

    /// The row that says a newer host is out, with Install (or why it can't be, or how it goes).
    /// Nothing while there is nothing newer.
    fn update_notice(&self, u: &host::Update, c: &mut Cards, p: &Palette, cx: &mut Context<Self>) {
        let Some(newer) = u.newer.as_deref() else { return };
        let title = format!("remoteman host {newer} is available");
        let (words, button) = match u.state.as_str() {
            "downloading" => (format!("Downloading {newer}…"), None),
            "installing" => (format!("Installing {newer}: the host restarts, and this app closes and comes back in a minute or two."), None),
            _ if !u.can_install => (format!("This PC has {}. {}", u.version, sentence(&u.why_not)), None),
            "failed" => (format!("This PC has {}. {}", u.version, sentence(&u.words)), Some("Try again")),
            _ => (format!("This PC has {}, and installing gets {newer} from remoteman.ruxn.com. It takes a minute or two, while no device can connect.", u.version), Some("Install")),
        };
        let button = button.map(|text| ui::button("install", text, BtnKind::Primary, true, p, HostApp::on(cx, AppMessage::Install)));
        c.row(&title, Some(&words), button);
    }

    /// Turning the second factor on: the key to put into the app, and the first code from it.
    fn second_factor_card(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(setup) = &self.second_factor else { return div().into_any_element() };
        let ready = self.code.read(cx).text().trim().len() == 6;
        let copy = |text: String| {
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()))
        };
        let key = copy_line("second-factor-key", &setup.grouped, p, copy(setup.grouped.replace(' ', "")))
            .font_family(remoteman_ui::theme::monospace_family())
            .text_size(px(20.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text);
        drive::text(&setup.grouped);
        let link = copy_line("second-factor-link", &format!("Or, for an app that takes a link: {}", setup.uri), p, copy(setup.uri.clone()))
            .text_size(px(11.5))
            .text_color(p.subtext);
        let field = text_input::field(&self.code, "Code from the authenticator app", p, cx);
        ui::inset(
            vec![
                ui::words("In the authenticator app, add an account and choose to enter a setup key. Give it this key (spaces don't matter; the account type is time-based):", p),
                key.into_any_element(),
                link.into_any_element(),
                ui::caption("Click the key or the link to copy it.", p),
                div().pt(px(4.0)).text_size(px(12.0)).text_color(p.subtext).child("The six-digit code the app shows now").into_any_element(),
                div().w(px(220.0)).child(field).into_any_element(),
                div()
                    .flex()
                    .gap(px(8.0))
                    .child(ui::button("second-factor-on", "Turn on", BtnKind::Primary, ready, p, HostApp::on(cx, AppMessage::SecondFactorConfirm)))
                    .child(ui::button("second-factor-cancel", "Cancel", BtnKind::Secondary, true, p, HostApp::on(cx, AppMessage::SecondFactor(false))))
                    .into_any_element(),
                ui::caption("Devices are asked for a code only after you have typed one that the app shows.", p),
            ],
            p,
        )
    }

    fn revoke_dialog(&self, device: &Device, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        ui::dialog(
            &format!("Revoke {}?", device.name),
            vec![dialog_words("It is disconnected if it is connected now, and has to be paired again before it can connect.", p)],
            vec![
                ui::button("revoke-cancel", "Cancel", BtnKind::Secondary, true, p, HostApp::on(cx, AppMessage::Revoked(false))),
                ui::button("revoke-yes", "Revoke", BtnKind::Danger, true, p, HostApp::on(cx, AppMessage::Revoked(true))),
            ],
            p,
        )
    }
}

/// The question put to the owner when a new device wants to pair.
fn pair_dialog(pending: &Pending, p: &Palette, cx: &mut Context<HostApp>) -> AnyElement {
    let (name, code, key) = (&pending.name, host::code(&pending.code), host::short_key(&pending.fingerprint));
    drive::text(&code);
    ui::dialog(
        &format!("Pair with {name}?"),
        vec![
            dialog_words(&format!("It shows {code} if it is the device in front of you."), p),
            div()
                .w_full()
                .py(px(6.0))
                .rounded(px(10.0))
                .bg(p.well_bg)
                .flex()
                .justify_center()
                .text_size(px(40.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(code.clone())
                .into_any_element(),
            ui::caption(&format!("Its key: {key}"), p),
        ],
        vec![
            ui::button("pair-refuse", "Refuse", BtnKind::Secondary, true, p, HostApp::on(cx, AppMessage::Answer(false))),
            ui::button("pair-accept", "Codes match", BtnKind::Primary, true, p, HostApp::on(cx, AppMessage::Answer(true))),
        ],
        p,
    )
}

fn install_dialog(newer: &str, device: &str, p: &Palette, cx: &mut Context<HostApp>) -> AnyElement {
    ui::dialog(
        &format!("Install remoteman host {newer} now?"),
        vec![dialog_words(&format!("{device} is connected. Installing disconnects it, and no device can connect for a minute or two while the host restarts."), p)],
        vec![
            ui::button("install-no", "Not now", BtnKind::Secondary, true, p, HostApp::on(cx, AppMessage::Installed(false))),
            ui::button("install-yes", "Disconnect and install", BtnKind::Primary, true, p, HostApp::on(cx, AppMessage::Installed(true))),
        ],
        p,
    )
}

/// What one device may do: a switch for each, under its row. A change is told to the host in its
/// words (`device FINGERPRINT view-only on`, `device FINGERPRINT allow files off`).
fn permissions(d: &Device, p: &Palette, cx: &mut Context<HostApp>) -> AnyElement {
    let perms = d.permissions;
    let fp = &d.fingerprint;
    let line = |id: &str, label: &str, on: bool, words: String, cx: &mut Context<HostApp>| -> AnyElement {
        let app = cx.entity().downgrade();
        let toggled = move |now: bool, window: &mut Window, cx: &mut gpui::App| {
            let words = format!("{words} {}", if now { "on" } else { "off" });
            let _ = app.update(cx, |app, cx| app.update(AppMessage::Tell(words), window, cx));
        };
        let name = format!("{} for {}", label.split(" (").next().unwrap_or(label), d.name);
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(p.text).child(label.to_string()))
            .child(ui::switch(&format!("{id}-{fp}"), &name, on, true, p, toggled))
            .into_any_element()
    };
    // "View only" is the opposite of the device's right to control this PC.
    let lines = vec![
        line("view-only", "View only (it sees the screen but can't control this PC)", !perms.input, format!("device {fp} view-only"), cx),
        line("clipboard", "Clipboard", perms.clipboard, format!("device {fp} allow clipboard"), cx),
        line("files", "Files", perms.files, format!("device {fp} allow files"), cx),
        line("sound", "Sound", perms.sound, format!("device {fp} allow sound"), cx),
        line("mic", "Microphone", perms.mic, format!("device {fp} allow mic"), cx),
        line("camera", "Camera", perms.camera, format!("device {fp} allow camera"), cx),
    ];
    ui::inset(lines, p)
}

/// Words for the host from a button.
fn tell(cx: &Context<HostApp>, words: &'static str) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
    HostApp::on(cx, AppMessage::Tell(words.to_string()))
}

/// A value shown on a row's right (not a control).
fn value(text: &str, p: &Palette) -> AnyElement {
    drive::text(text);
    div().text_size(px(13.0)).text_color(p.subtext).child(text.to_string()).into_any_element()
}

fn dialog_words(text: &str, p: &Palette) -> AnyElement {
    drive::text(text);
    div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.subtext).child(text.to_string()).into_any_element()
}

/// The host's words as a sentence: a capital first, a full stop last.
fn sentence(words: &str) -> String {
    let mut chars = words.trim().chars();
    let mut out: String = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    out.push_str(chars.as_str());
    if !out.is_empty() && !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}
