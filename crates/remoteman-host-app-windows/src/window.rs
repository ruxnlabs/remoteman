//! The window: from crates/remoteman-host-ui as on Linux and macOS, the unified title bar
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
use remoteman_ui::shell::TitleBarChrome;
use remoteman_ui::{Palette, drive, text_input};

use crate::app::{AppMessage, HostApp};
use crate::host::{Status, Unreached};

const ABOUT: &str = "This app shows and changes what the host on this PC does. The host (remoteman-host.exe) runs on its own: closing this window, or quitting, leaves it sharing as it is.";

impl Render for HostApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drive::begin_frame();
        let p = self.palette(window);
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
        let titlebar = shared::title_bar(&frame, &act, &TitleBarChrome::windows(window.is_maximized()), &p);
        let body = shared::body(&mut frame, &act, &p);
        let over = shared::overlays(&mut frame, &act, &p);
        drive::end_frame();
        // No background of its own: the title bar and the page paint theirs over the backdrop (two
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
                .map(|d| shared::Device { name: d.name.clone(), fingerprint: d.fingerprint.clone(), connected: d.connected, joined: d.joined, view_only: !d.permissions.input, permissions: Some(perms(&d.permissions)) })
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
        h.relay = Some(shared::RelayDisplay {
            addr: s.relay.addr.clone(),
            tls_addr: s.relay.tls_addr.clone(),
            tls_cert_fp: s.relay.tls_cert_fp.clone(),
            has_token: s.relay.has_token,
            state: s.relay.state.clone(),
            observed: s.relay.observed.clone(),
            error: s.relay.error.clone(),
            client_path: s.relay.path_label().map(str::to_owned),
            restart_needed: s.relay.restart_needed,
        });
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
        if let Some(s) = s
            && let Some((labels, values, selected)) = windows_gpu_choices(s)
        {
            let enabled = s.client.is_none();
            let said = if !enabled {
                "The graphics card that renders and encodes the remote desktop. Disconnect the active device to switch.".to_owned()
            } else if !s.active_gpu.is_empty() {
                format!("The graphics card that renders and encodes the remote desktop. Active: {}.", s.active_gpu)
            } else {
                "The graphics card that renders and encodes the remote desktop.".to_owned()
            };
            let open = self.open_menu.as_deref() == Some("gpu");
            let view = cx.entity().downgrade();
            let on_open = move |now: bool, window: &mut Window, cx: &mut gpui::App| {
                let _ = view.update(cx, |app, cx| {
                    app.open_menu = if now { Some("gpu".into()) } else { None };
                    cx.notify();
                });
                window.refresh();
            };
            let view_pick = cx.entity().downgrade();
            let on_pick = move |i: usize, window: &mut Window, cx: &mut gpui::App| {
                if i != selected
                    && let Some(choice) = values.get(i).cloned()
                {
                    let _ = view_pick.update(cx, |app, cx| app.update(AppMessage::Gpu(choice), window, cx));
                }
                window.refresh();
            };
            picture.row("Graphics card", Some(&said), Some(ui::dropdown("gpu", "Graphics card", &labels, selected, enabled, open, p, on_open, on_pick)));
        }
        picture.row("Encoder", Some("On the graphics card: AV1 10-bit and HEVC 10-bit; HEVC 4:4:4 and HDR where the card's NVENC has them"), Some(shared::value("Automatic", p)));
        extras.sharing = vec![getting_in, picture];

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
        if self.relay_dialog.open {
            extras.dialog = Some(self.relay_dialog.draw(p, cx));
        }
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

/// A device's permissions as the shared window shows them.
fn perms(p: &crate::host::Permissions) -> shared::Permissions {
    shared::Permissions { input: p.input, clipboard: p.clipboard, files: p.files, sound: p.sound, mic: p.mic, camera: p.camera }
}

/// Build `(labels, values, selected)` for the Windows `Graphics card` dropdown.
/// Returns `None` when fewer than 2 distinct hardware adapter names exist (since `SETGPU`
/// matches adapters by friendly name).
fn windows_gpu_choices(s: &Status) -> Option<(Vec<String>, Vec<String>, usize)> {
    if s.gpus.len() < 2 {
        return None;
    }
    let mut labels = vec!["Automatic".to_owned()];
    let mut values = vec!["auto".to_owned()];
    for g in &s.gpus {
        if values.iter().any(|v| v.eq_ignore_ascii_case(&g.name)) {
            continue;
        }
        let label = if g.vram_mb >= 1024 {
            format!("{} ({} GB)", g.name, (g.vram_mb + 512) / 1024)
        } else {
            g.name.clone()
        };
        labels.push(label);
        values.push(g.name.clone());
    }
    if values.len() < 3 {
        return None;
    }
    let selected = values.iter().position(|v| v.eq_ignore_ascii_case(&s.gpu)).unwrap_or(0);
    Some((labels, values, selected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Gpu;

    #[test]
    fn windows_gpu_choices_deduplicates_and_hides_single_model() {
        let mut s = Status::default();
        s.gpu = "AMD Radeon(TM) Graphics".into();
        s.gpus = vec![
            Gpu { name: "NVIDIA GeForce RTX 4090".into(), vram_mb: 24564 },
            Gpu { name: "AMD Radeon(TM) Graphics".into(), vram_mb: 512 },
        ];
        let (labels, values, selected) = windows_gpu_choices(&s).unwrap();
        assert_eq!(labels, vec!["Automatic", "NVIDIA GeForce RTX 4090 (24 GB)", "AMD Radeon(TM) Graphics"]);
        assert_eq!(values, vec!["auto", "NVIDIA GeForce RTX 4090", "AMD Radeon(TM) Graphics"]);
        assert_eq!(selected, 2);

        // Two identical adapter names cannot be distinguished by SETGPU name matching.
        s.gpus = vec![
            Gpu { name: "NVIDIA GeForce RTX 4090".into(), vram_mb: 24564 },
            Gpu { name: "nvidia geforce rtx 4090".into(), vram_mb: 24564 },
        ];
        assert!(windows_gpu_choices(&s).is_none());
    }
}
