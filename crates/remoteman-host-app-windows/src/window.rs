//! The window: the titlebar and, from crates/remoteman-host-ui as on Linux and macOS, the sidebar
//! (Sharing, Devices, About), the pages, the news line and the dialogs. What only Windows' host
//! has goes in the shared pages' places for it: what each device may do, the authenticator code,
//! how a locked PC lets a device in, the encoder, and Steam's microphone.
//!
//! What it shows is the app's state (app.rs); what the owner does goes back as a `Do` (the
//! shared parts) or an `AppMessage` (this app's own).

use std::rc::Rc;

use gpui::{AnyElement, Context, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div, px};
use remoteman_host_ui::{self as shared, Act, Card, Dialog, Extras, Frame, Host, Reach};
use remoteman_ui::app_window as ui;
use remoteman_ui::components::{BtnKind, copy_line};
use remoteman_ui::{Palette, drive, text_input};

use crate::app::{AppMessage, HostApp};
use crate::host::{Device, Status, Unreached};

const ABOUT: &str = "This app shows and changes what the host on this PC does. The host (remoteman-host.exe) runs on its own: closing this window, or quitting, leaves it sharing as it is.";

impl Render for HostApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drive::begin_frame();
        let p = self.palette(window);
        let titlebar = ui::titlebar("remoteman host", window.is_maximized(), &p);
        let act: Act = {
            let app = cx.entity().downgrade();
            Rc::new(move |what, window, cx| {
                let _ = app.update(cx, |app, cx| app.act(what, window, cx));
            })
        };
        let host = self.host();
        // One dialog at a time: the pairing question goes first. Hiding the window with it open
        // doesn't answer it (it is asked again in the next window, until the host's minute is up).
        let dialog = if let Some(pending) = &self.asking {
            Some(Dialog::Pair { name: pending.name.clone(), code: pending.code.clone(), key: Some(pending.fingerprint.clone()) })
        } else if let Some(device) = &self.revoking {
            Some(Dialog::Revoke { name: device.name.clone() })
        } else {
            self.installing.as_ref().map(|(newer, device)| Dialog::Install { newer: newer.clone(), device: device.clone() })
        };
        let mut frame = Frame {
            host: &host,
            page: self.page,
            look: self.look,
            open_menu: self.open_menu.as_deref(),
            news: self.news.as_deref(),
            dialog: dialog.as_ref(),
            extras: self.extras(&p, cx),
        };
        let body = shared::body(&mut frame, &act, &p);
        let over = shared::overlays(&mut frame, &act, &p);
        drive::end_frame();
        // No background of its own: the sidebar and the page paint theirs over the backdrop (two
        // translucent layers stacked would hide its blur).
        div().size_full().relative().text_color(p.text).flex().flex_col().child(titlebar).child(body).children(over)
    }
}

impl HostApp {
    /// What the window shows of the host, in the words every host's window uses.
    fn host(&self) -> Host {
        let pc = self.pc();
        let mut h = Host::asking("PC", pc.clone());
        h.about = ABOUT.to_owned();
        match &self.status {
            Err(why) => {
                let (title, words) = match why {
                    Unreached::Refused => ("Sharing couldn't be read", "The host (remoteman-host.exe) is running but didn't let this app ask it how it stands, so nothing here can be shown or changed."),
                    Unreached::NoHost => ("Sharing couldn't start", "The host (remoteman-host.exe) isn't running, so devices can't connect. It runs as the service \"remoteman host\", which starts with Windows; start it in Services, or restart the PC, and this page follows."),
                };
                h.reach = Reach::Down { pill: "Host not running".into(), title: title.into(), words: words.into(), startable: false };
                h.host_line = match why {
                    Unreached::Refused => format!("Running on port {}, but its pipe refused this user", self.port),
                    Unreached::NoHost => format!("Not running (nothing answers on port {})", self.port),
                };
                // The settings are shown, off, until the host can say them.
                h.clipboard = Some(false);
                h.files = Some(false);
                h.second_device = Some(0);
                h.lock_on_leave = Some(false);
                h.speakers = Some(false);
                h.notify = Some(false);
                h.connections = Some(Vec::new());
            }
            Ok(s) => self.fill(&mut h, s, &pc),
        }
        h
    }

    fn fill(&self, h: &mut Host, s: &Status, pc: &str) {
        h.reach = if s.paused { Reach::Paused } else { Reach::Sharing };
        h.settable = true;
        h.status = Some(s.words(pc));
        h.connected = s.client.is_some();
        h.pairing = s.pairing;
        h.can_send_file = s.files;
        h.devices = Some(
            s.devices
                .iter()
                .map(|d| shared::Device { name: d.name.clone(), fingerprint: d.fingerprint.clone(), connected: d.connected, joined: d.joined, view_only: !d.permissions.input })
                .collect(),
        );
        h.clipboard = Some(s.clipboard);
        h.files = Some(s.files);
        h.second_device = Some(match s.second_device.as_str() {
            "watch" => 1,
            "control" => 2,
            _ => 0,
        });
        h.lock_on_leave = Some(s.lock_on_leave);
        h.speakers = Some(s.speakers_follow);
        h.notify = Some(s.notify);
        h.connections = Some(
            s.connections
                .iter()
                .rev()
                .map(|conn| {
                    let detail = if conn.reason.is_empty() { format!("{} · {}", conn.when(), conn.address) } else { format!("{} · {} · {}", conn.when(), conn.address, conn.reason) };
                    (conn.words(), detail)
                })
                .collect(),
        );
        h.address = Some(crate::system::reach(&s.address));
        h.fingerprint = Some(s.fingerprint.clone());
        h.host_line = format!("Running, listening on {}", s.address);
        h.update = s.update.clone();
    }

    /// What only Windows' host has, in the shared pages' places for it.
    fn extras(&self, p: &Palette, cx: &mut Context<Self>) -> Extras {
        let s = self.status.as_ref().ok();
        let mut extras = Extras::default();

        let mut getting_in = Card::new(Some("Getting in"));
        getting_in.row(
            "Locked, or nobody signed in",
            Some("The host runs from the moment Windows starts. A paired device that comes while this PC is locked, or before anyone has signed in, is asked for the password or PIN, which the host types into Windows' own screen; it locks again when the device leaves."),
            Some(shared::value("On", p)),
        );
        let mut picture = Card::new(Some("Picture"));
        picture.row("Encoder", Some("On the graphics card: AV1 10-bit and HEVC 10-bit; HEVC 4:4:4 and HDR where the card's NVENC has them"), Some(shared::value("Automatic", p)));
        extras.sharing = vec![getting_in, picture];

        if let Some(s) = s {
            extras.device = s.devices.iter().map(|d| (d.fingerprint.clone(), permissions(d, p, cx))).collect();
        }

        let mut security = Card::new(Some("Security"));
        let on = s.is_some_and(|s| s.second_factor.is_some());
        security.row(
            "Ask for a code from an authenticator app",
            Some("Besides its key, a paired device has to give the six-digit code from an app such as Microsoft Authenticator or Google Authenticator"),
            Some(ui::switch("second-factor", "Ask for a code from an authenticator app", on || self.second_factor.is_some(), s.is_some(), p, HostApp::on_switch(cx, AppMessage::SecondFactor))),
        );
        if self.second_factor.is_some() {
            security.add(self.second_factor_card(p, cx));
        }
        if let Some(remembered) = s.and_then(|s| s.second_factor) {
            let words = if remembered == 0 { "No device has been told not to ask again".to_string() } else { format!("{remembered} device(s) are not asked for a code for 30 days") };
            security.row("Forget remembered devices", Some(&words), Some(ui::button("forget", "Forget", BtnKind::Secondary, remembered > 0, p, HostApp::on(cx, AppMessage::Tell("second-factor forget".into())))));
        }
        extras.devices = vec![security];

        let mic = if s.is_some_and(|s| s.microphone) { "Played into Steam Streaming Microphone" } else { "Needs Steam's Streaming Microphone, which isn't installed" };
        extras.about = vec![("Microphone of a device".into(), Some(mic.into()))];
        extras
    }

    /// Turning the second factor on: the key to put into the app, and the first code from it.
    fn second_factor_card(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(setup) = &self.second_factor else { return div().into_any_element() };
        let ready = self.code.read(cx).text().trim().len() == 6;
        let copy = |text: String| move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
        let key = copy_line("second-factor-key", &setup.grouped, p, copy(setup.grouped.replace(' ', "")))
            .font_family(remoteman_ui::theme::monospace_family())
            .text_size(px(20.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text);
        drive::text(&setup.grouped);
        let link = copy_line("second-factor-link", &format!("Or, for an app that takes a link: {}", setup.uri), p, copy(setup.uri.clone())).text_size(px(11.5)).text_color(p.subtext);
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
