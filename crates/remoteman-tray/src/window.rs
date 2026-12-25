//! The window: from crates/remoteman-host-ui as on Windows and macOS, the unified title bar
//! (Sharing, Devices, About), the pages, the news line and the dialogs. What only Linux's
//! host has goes in the shared pages' places for it: this app's start at sign-in, the
//! whole-computer install, the graphics card, how a locked computer lets a device in, this
//! AppImage's own updates.
//!
//! What it shows is the controller's state (core.rs); what its owner does goes back as a `Do` (the
//! shared parts) or an `Action` (this app's own).
//! The frame, its shadow and its buttons are the window's own: Wayland compositors such as GNOME's
//! draw none.

use std::rc::Rc;
use std::time::Duration;

use gpui::{AnyElement, AppContext, Context, IntoElement, ParentElement, Render, Styled, TitlebarOptions, Window, WindowBounds, WindowDecorations, WindowOptions, div, px};
use remoteman_host_ui::{self as shared, Act, Card, Do, Extras, Frame, Host, Look, Reach, look_of};
use remoteman_ui::app_window as ui;
use remoteman_ui::components::BtnKind;
use remoteman_ui::frame;
use remoteman_ui::shell::TitleBarChrome;
use remoteman_ui::window_buttons::ButtonLayout;
use remoteman_ui::{CustomThemeColors, Palette, ThemeFlavor, drive, window_placement};

use crate::core::{Action, Controller, Core, Dialog, Whole};
use crate::host::{self, State};
use crate::system::{self, GRAPHICS, GRAPHICS_SAID, UNLOCKS, sentence};
use crate::tray::words;
use remoteman_update::appimage::Status;
use remoteman_update::{Mode, State as UpdateState};

const TITLE: &str = "Remoteman Host";
const SIZE: (f32, f32) = (900.0, 680.0);
const MIN_SIZE: (f32, f32) = (640.0, 480.0);

pub struct HostWindow {
    ctrl: Controller,
    /// The theme asked for at the start (`--theme`): it stands over the one chosen.
    theme: ThemeFlavor,
    /// The look chosen on the About page.
    look: Look,
    /// The desktop's titlebar button layout, once the Settings portal has said it.
    buttons: Option<ButtonLayout>,
    /// The drop-down that is open, by its id.
    open_menu: Option<String>,
    /// The state's change count when last drawn.
    seen: u64,
    relay_dialog: crate::relay_dialog::RelayDialog,
}

/// Opens the window and runs until it closes (or the app ends).
pub fn run(ctrl: Controller, theme: ThemeFlavor) {
    gpui_platform::application().run(move |cx| {
        remoteman_ui::text_input::bind_keys(cx);
        let size = gpui::size(px(SIZE.0), px(SIZE.1));
        let (display_id, bounds) = window_placement::centered_window_bounds(size, cx);
        let look = Look::load(&system::state_dir());
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some(TITLE.into()), appears_transparent: true, traffic_light_position: None }),
                window_background: look_of(look).1.framed_window_background(),
                display_id,
                window_min_size: Some(gpui::size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
                // The compositor draws no frame: the window draws its own.
                window_decorations: Some(WindowDecorations::Client),
                // The launcher entry's and the icon's name.
                app_id: Some("dev.remoteman.Host".into()),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title(TITLE);
                let view = cx.new(|cx| {
                    cx.observe_window_appearance(window, |_, window, _| window.refresh()).detach();
                    HostWindow { ctrl: ctrl.clone(), theme, look, buttons: None, open_menu: None, seen: u64::MAX, relay_dialog: crate::relay_dialog::RelayDialog::new(cx) }
                });
                follow_button_layout(&view, cx);
                drive::attach(&view, window, cx);
                // What the controller changed, every 100 ms.
                let watched = view.clone();
                window
                    .spawn(cx, async move |cx| {
                        loop {
                            cx.background_executor().timer(Duration::from_millis(100)).await;
                            let done = cx.update(|window, cx| {
                                watched.update(cx, |view, cx| {
                                    let (changes, raise, quit) = {
                                        let mut core = view.ctrl.core();
                                        let raise = std::mem::take(&mut core.raise);
                                        (core.changes, raise, core.quit)
                                    };
                                    if quit {
                                        cx.quit();
                                        return;
                                    }
                                    if raise {
                                        window.activate_window();
                                    }
                                    if changes != view.seen {
                                        cx.notify();
                                    }
                                })
                            });
                            if done.is_err() {
                                return;
                            }
                        }
                    })
                    .detach();
                view
            },
        );
        cx.spawn(async move |cx| {
            let opened = opened.await;
            cx.update(|cx| {
                match opened {
                    Ok(_) => system::say(format_args!("window: open")),
                    Err(e) => {
                        system::say_err(format_args!("remoteman-tray: the window couldn't open ({e})"));
                        cx.quit();
                    }
                }
                cx.activate(true);
            });
        })
        .detach();
    });
}

/// The titlebar's buttons follow the desktop's layout, from the Settings portal, and its changes.
/// With no portal, or none within a second, they are minimize, maximize and close on the right.
fn follow_button_layout(view: &gpui::Entity<HostWindow>, cx: &mut gpui::App) {
    view.update(cx, |_, cx| {
        cx.spawn(async move |this, cx| {
            frame::watch_button_layout(|layout| {
                let _ = this.update(cx, |view, cx| {
                    view.buttons = Some(ButtonLayout::parse(&layout));
                    cx.notify();
                });
            })
            .await;
            let _ = this.update(cx, |view, cx| {
                view.buttons.get_or_insert_with(ButtonLayout::default);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |view, cx| {
                if view.buttons.is_none() {
                    view.buttons = Some(ButtonLayout::default());
                    cx.notify();
                }
            });
        })
        .detach();
    });
}

impl HostWindow {
    pub(crate) fn close_relay_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.relay_dialog.open = false;
        cx.notify();
        window.refresh();
    }

    pub(crate) fn save_relay_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cmd = self.relay_dialog.save_command(cx);
        self.relay_dialog.open = false;
        self.ctrl.act(Action::Tell(cmd));
        cx.notify();
        window.refresh();
    }

    /// A button's handler that does `action`.
    fn on(&self, action: Action) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
        let ctrl = self.ctrl.clone();
        move |_, window, _| {
            ctrl.act(action.clone());
            window.refresh();
        }
    }

    /// A switch's handler: `action` with what it was switched to.
    fn on_switch(&self, action: fn(bool) -> Action) -> impl Fn(bool, &mut Window, &mut gpui::App) + 'static {
        let ctrl = self.ctrl.clone();
        move |on, window, _| {
            ctrl.act(action(on));
            window.refresh();
        }
    }

    /// A drop-down whose choice becomes words for the host: `words[i]` for choice `i`.
    #[allow(clippy::too_many_arguments, reason = "a drop-down and what its choices tell the host")]
    fn dropdown(&self, id: &str, name: &str, options: &[String], selected: usize, enabled: bool, words: Vec<String>, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let key = id.to_owned();
        let open = self.open_menu.as_deref() == Some(id);
        let view = cx.entity().downgrade();
        let on_open = move |now: bool, window: &mut Window, cx: &mut gpui::App| {
            let key = key.clone();
            let _ = view.update(cx, |view, cx| {
                view.open_menu = if now { Some(key) } else { None };
                cx.notify();
            });
            window.refresh();
        };
        let ctrl = self.ctrl.clone();
        let on_pick = move |i: usize, window: &mut Window, _: &mut gpui::App| {
            if i != selected
                && let Some(words) = words.get(i)
            {
                ctrl.act(Action::Tell(words.clone()));
            }
            window.refresh();
        };
        ui::dropdown(id, name, &options, selected, enabled, open, p, on_open, on_pick)
    }

    fn palette(&self, window: &Window) -> Palette {
        let (theme, backdrop, accent) = look_of(self.look);
        Palette::build(if self.theme == ThemeFlavor::System { theme } else { self.theme }, accent, backdrop, &CustomThemeColors::default(), window.appearance())
    }

    /// What the owner did in the window's shared parts, in this app's terms.
    fn act(&mut self, what: Do, window: &mut Window, cx: &mut Context<Self>) {
        let tell = |words: String| Action::Tell(words);
        let switch = |what: &str, on: bool| Action::Tell(format!("allow {what} {}", if on { "on" } else { "off" }));
        let action = match what {
            Do::Menu(open) => {
                self.open_menu = open;
                cx.notify();
                return;
            }
            Do::Look(look) => {
                self.look = look;
                if let Err(e) = look.save(&system::state_dir()) {
                    eprintln!("remoteman-tray: the look couldn't be kept: {e}");
                }
                window.set_background_appearance(look_of(look).1.framed_window_background());
                cx.notify();
                return;
            }
            Do::Page(page) => Action::Page(page),
            Do::NewsClosed => Action::NewsClosed,
            Do::Share(on) => Action::Share(on),
            Do::Pair(true) => Action::Pair,
            Do::Pair(false) => tell("pair off".into()),
            Do::Disconnect => tell("drop".into()),
            Do::SendFile => Action::SendFile,
            Do::Revoke(fingerprint) => {
                let core = self.ctrl.snapshot();
                let Some(State::Sharing { devices, .. }) = &core.state else { return };
                match devices.iter().find(|d| d.fingerprint == fingerprint) {
                    Some(device) => Action::Revoke(device.clone()),
                    None => return,
                }
            }
            Do::Revoked(yes) => Action::Revoked(yes),
            Do::Answer(yes) => Action::Answer(yes),
            Do::Install => Action::Install,
            Do::Installed(yes) => Action::Installed(yes),
            Do::CheckUpdates => tell("update check".into()),
            Do::AutoUpdate(on) => tell(format!("set updates {}", if on { "install" } else { "check" })),
            Do::Clipboard(on) => switch("clipboard", on),
            Do::Files(on) => switch("files", on),
            Do::Notify(on) => Action::Notify(on),
            Do::CopyFingerprint => {
                if let Some(State::Sharing { fingerprint, .. }) = &self.ctrl.snapshot().state {
                    crate::relay_dialog::copy_to_clipboard(fingerprint, cx);
                }
                return;
            }
            Do::EditRelay => {
                let info = match &self.ctrl.snapshot().state {
                    Some(State::Sharing { relay, .. }) => relay.clone(),
                    _ => host::RelayInfo::default(),
                };
                self.relay_dialog.open_with(&info, window, cx);
                return;
            }
            Do::ClearRelay => crate::relay_dialog::clear_action(),
            // Not settings this host has: their rows aren't shown.
            Do::SecondDevice(_) | Do::LockOnLeave(_) | Do::Speakers(_) | Do::Permit(..) => return,
        };
        self.ctrl.act(action);
        window.refresh();
    }
}

impl Render for HostWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drive::begin_frame();
        let core = self.ctrl.snapshot();
        self.seen = core.changes;
        let p = self.palette(window);
        let layout = self.buttons.clone().unwrap_or_else(|| ButtonLayout { left: Vec::new(), right: Vec::new() });
        let corner = if p.main_bg.a < 1.0 { frame::corner_radius(window) } else { px(0.0) };
        let act: Act = {
            let view = cx.entity().downgrade();
            Rc::new(move |what, window, cx| {
                let _ = view.update(cx, |view, cx| view.act(what, window, cx));
            })
        };
        let host = host_of(&core);
        // One dialog at a time: the pairing question goes first. Closing the window with it open
        // doesn't answer it (it is asked again in the next window, until the host's time is up).
        let dialog = if let Some(pending) = &core.asking {
            Some(shared::Dialog::Pair { name: pending.name.clone(), code: pending.code.clone(), key: None })
        } else {
            match &core.dialog {
                Some(Dialog::Revoke(device)) => Some(shared::Dialog::Revoke { name: device.name.clone() }),
                Some(Dialog::InstallUpdate { newer, device }) => Some(shared::Dialog::Install { newer: newer.clone(), device: device.clone() }),
                _ => None,
            }
        };
        let mut frame = Frame {
            host: &host,
            page: core.page,
            look: self.look,
            open_menu: self.open_menu.as_deref(),
            news: core.news.as_deref(),
            dialog: dialog.as_ref(),
            extras: self.extras(&core, &p, cx),
        };
        let titlebar = shared::title_bar(&frame, &act, &TitleBarChrome::linux(layout, window.is_maximized(), corner, Rc::new(|window, _| window.remove_window())), &p);
        let body = shared::body(&mut frame, &act, &p);
        let over = shared::overlays(&mut frame, &act, &p);
        drive::end_frame();
        // No background of its own: the title bar and the page paint theirs over the backdrop (two
        // translucent layers stacked would hide its blur).
        let root = div().size_full().relative().text_color(p.text).flex().flex_col().child(titlebar).child(body).children(over);
        frame::framed(root, &p, window)
    }
}

/// What the window shows of the host, in the words every host's window uses.
fn host_of(core: &Core) -> Host {
    let mut h = Host::asking("computer", core.name.clone());
    h.about = format!("Version {}. Shares this computer's screen with your paired devices. The host runs on its own: closing this window leaves it sharing as it is.", env!("CARGO_PKG_VERSION"));
    h.notify = Some(core.notify);
    h.notify_here = true;
    h.update = core.update.clone();
    h.host_line = "Not asked yet".into();
    let Some(state) = &core.state else { return h };
    h.status = Some(words(state, &core.name));
    match state {
        State::Failed(why) => {
            h.reach = Reach::Down { pill: "Sharing couldn't start".into(), title: "Sharing couldn't start".into(), words: sentence(why), startable: true };
            h.host_line = sentence(why);
        }
        State::Paused => {
            h.reach = Reach::Paused;
            h.host_line = "Not sharing: no device can connect".into();
        }
        State::Sharing { fingerprint, port, pairing, clipboard, files, client, devices, relay, .. } => {
            h.reach = Reach::Sharing;
            h.settable = true;
            h.connected = client.is_some();
            h.pairing = *pairing;
            h.can_send_file = *files;
            h.devices = Some(devices.iter().map(|d| shared::Device { name: d.name.clone(), fingerprint: d.fingerprint.clone(), connected: d.connected, joined: false, view_only: false, permissions: None }).collect());
            h.clipboard = Some(*clipboard);
            h.files = Some(*files);
            let (name, ip) = host::reach(*port);
            h.address = Some(if ip.is_empty() { name } else { format!("{name}  ·  also {ip}") });
            h.fingerprint = Some(fingerprint.clone());
            h.relay = Some(shared::RelayDisplay {
                addr: relay.addr.clone(),
                tls_addr: relay.tls_addr.clone(),
                tls_cert_fp: relay.tls_cert_fp.clone(),
                has_token: relay.has_token,
                state: relay.state.clone(),
                observed: relay.observed.clone(),
                error: relay.error.clone(),
                client_path: relay.path_label().map(str::to_owned),
                restart_needed: relay.restart_needed,
            });
            h.host_line = format!("Running, listening on port {port}");
        }
    }
    // Shown off, until sharing is on and the host can say them.
    h.clipboard.get_or_insert(false);
    h.files.get_or_insert(false);
    h
}

impl HostWindow {
    /// What only Linux's host has, in the shared pages' places for it.
    fn extras(&self, core: &Core, p: &Palette, cx: &mut Context<Self>) -> Extras {
        let mut extras = Extras::default();
        let mut this_app = Card::new(Some("This app"));
        this_app.row(
            "Open Remoteman Host when I sign in",
            Some("The icon in the top bar. Sharing itself starts at sign-in once it has been turned on"),
            Some(ui::switch("autostart", "Open Remoteman Host when I sign in", core.autostart, true, p, self.on_switch(Action::Autostart))),
        );
        extras.sharing.push(this_app);
        if let Some(card) = self.whole(core, p) {
            extras.sharing.push(card);
        }
        if let Some(State::Sharing { graphics, .. }) = &core.state
            && (graphics.two || graphics.cards.len() > 1)
        {
            let mut picture = Card::new(Some("Picture"));
            let said = if graphics.now.is_empty() { GRAPHICS_SAID.to_owned() } else { format!("{GRAPHICS_SAID} Now: {}.", graphics.now) };
            let (labels, values, selected) = graphics_choices(graphics);
            let words = values.into_iter().map(|v| format!("allow graphics {v}")).collect();
            picture.row("Graphics card", Some(&said), Some(self.dropdown("graphics", "Graphics card", &labels, selected, true, words, p, cx)));
            extras.sharing.push(picture);
        }

        let unlock = match &core.state {
            Some(State::Sharing { unlock, .. }) => Some(UNLOCKS.iter().position(|u| u.0 == unlock).unwrap_or(0)),
            _ => None,
        };
        let mut locked = Card::new(Some("When this computer is locked"));
        let unlock_labels: Vec<String> = UNLOCKS.iter().map(|u| u.1.to_owned()).collect();
        let words = UNLOCKS.iter().map(|u| format!("allow unlock {}", u.0)).collect();
        locked.row(
            "A paired device",
            Some("Unlocked for a device, this computer's own screens stay off unless the device mirrors them, and it locks again when the device leaves"),
            Some(self.dropdown("unlock", "A paired device", &unlock_labels, unlock.unwrap_or(0), unlock.is_some(), words, p, cx)),
        );
        extras.devices_end.push(locked);

        // The whole-computer host's updates where its daemon says how they stand (the shared
        // page draws them); otherwise this AppImage's own.
        if core.update.is_none()
            && let Some(own) = &core.own
        {
            extras.updates = Some(vec![self.own_updates(own, p)]);
        }
        extras.dialog = if self.relay_dialog.open {
            Some(self.relay_dialog.draw(p, cx))
        } else {
            match &core.dialog {
                Some(Dialog::Whole) => Some(self.whole_dialog(core, p)),
                Some(Dialog::WholeDone { title, body }) => Some(ui::dialog(title, vec![shared::dialog_words(body, p)], vec![ui::button("whole-ok", "OK", BtnKind::Primary, true, p, self.on(Action::CloseDialog))], p)),
                _ => None,
            }
        };
        extras
    }

    /// Sharing before anyone has signed in: the whole-computer host, as this AppImage can offer it.
    fn whole(&self, core: &Core, p: &Palette) -> Option<Card> {
        match &core.whole {
            Whole::Hidden => None,
            Whole::Offer => {
                let mut card = Card::new(Some("Before anyone has signed in"));
                card.row(
                    "Install for the whole computer",
                    Some("As it is, devices reach this computer only while you are signed in and it is unlocked or may be unlocked for them. Installed for the whole computer, sharing starts when the computer does: a device is shown the login screen when nobody is signed in."),
                    Some(ui::button("whole", if core.whole_busy { "Installing…" } else { "Install…" }, BtnKind::Secondary, !core.whole_busy, p, self.on(Action::Whole))),
                );
                Some(card)
            }
            Whole::Outdated(version) => {
                let mut card = Card::new(Some("The whole-computer host is out of date"));
                let said = format!(
                    "It was installed from an older version of this app{}, and keeps running that version until it is installed again from this one ({}). Your paired devices and settings stay as they are.",
                    version.as_ref().map(|v| format!(" ({v})")).unwrap_or_default(),
                    env!("CARGO_PKG_VERSION")
                );
                card.row("Update the whole-computer host", Some(&said), Some(ui::button("whole", if core.whole_busy { "Updating…" } else { "Update…" }, BtnKind::Primary, !core.whole_busy, p, self.on(Action::Whole))));
                Some(card)
            }
            Whole::Unsupported(manager) => {
                let mut card = Card::new(Some("Before anyone has signed in"));
                card.row("Sharing before anyone has signed in", Some(&format!("Devices reach this computer while you are signed in and it is unlocked or may be unlocked for them. Sharing before anyone has signed in needs GDM, Plasma Login or greetd as the login screen, and {manager}")), None);
                Some(card)
            }
        }
    }

    fn whole_dialog(&self, core: &Core, p: &Palette) -> AnyElement {
        let outdated = matches!(core.whole, Whole::Outdated(_));
        let (title, said, yes) = if outdated {
            (
                "Update the whole-computer host?",
                "The host in /usr/local/lib/remoteman is replaced with this version and restarted. A device connected now is disconnected for a moment. You are asked for an administrator's password.",
                "Update",
            )
        } else {
            (
                "Install for the whole computer?",
                "The host is copied to /usr/local/lib/remoteman and starts with the computer from now on, as a system service. Your paired devices stay paired. You are asked for an administrator's password.\n\nTo undo it: run this AppImage in a terminal with sudo and the word remove.",
                "Install",
            )
        };
        ui::dialog(
            title,
            vec![shared::dialog_words(said, p)],
            vec![ui::button("whole-no", "Cancel", BtnKind::Secondary, true, p, self.on(Action::WholeYes(false))), ui::button("whole-yes", yes, BtnKind::Primary, true, p, self.on(Action::WholeYes(true)))],
            p,
        )
    }

    /// This AppImage's own updates (crates/remoteman-update/src/appimage.rs): what is ready or
    /// available, Check now, and the switch to install them by themselves.
    fn own_updates(&self, own: &Status, p: &Palette) -> Card {
        let mut c = Card::new(Some("Updates"));
        if let Some(ready) = &own.ready {
            c.row(
                &format!("remoteman host {ready} is ready"),
                Some("It is in place of this AppImage and runs from the next start. Restarting takes a few seconds; sharing restarts with it once no device is connected."),
                Some(ui::button("own-restart", "Restart now", BtnKind::Primary, true, p, self.on(Action::OwnRestart))),
            );
        } else if let Some(newer) = &own.newer {
            let (said, button) = match (&own.state, &own.appimage) {
                (UpdateState::Downloading(_), _) => (format!("Downloading {newer}…"), None),
                (_, Err(why)) => (format!("This AppImage is {}. {}", own.this, sentence(why)), None),
                (UpdateState::Failed(why), _) => (format!("This AppImage is {}. {}", own.this, sentence(why)), Some("Try again")),
                _ => (format!("This AppImage is {}. Installing puts {newer} from remoteman.ruxn.com in its place.", own.this), Some("Install")),
            };
            let button = button.map(|text| ui::button("own-install", text, BtnKind::Primary, true, p, self.on(Action::OwnInstall)));
            c.row(&format!("remoteman host {newer} is available"), Some(&said), button);
        }
        let mut said = sentence(&own.words());
        if own.mode == Mode::Off {
            said.push_str(" It doesn't look for updates by itself.");
        }
        c.row(&format!("Version {}", own.this), Some(&said), Some(ui::button("own-check", "Check now", BtnKind::Secondary, !own.busy(), p, self.on(Action::OwnCheck))));
        let auto = own.mode == Mode::Install && own.can_install();
        let about = match &own.appimage {
            Ok(path) => format!("New versions are put in place of {}, and run from the next start.", path.display()),
            Err(why) => sentence(why),
        };
        let ctrl = self.ctrl.clone();
        let toggled = move |now: bool, window: &mut Window, _: &mut gpui::App| {
            if now != auto {
                ctrl.act(Action::OwnAuto(now));
            }
            window.refresh();
        };
        c.row("Install updates by themselves", Some(&about), Some(ui::switch("own-auto", "Install updates by themselves", auto, own.can_install(), p, toggled)));
        c
    }
}

/// Build `(labels, values, selected)` for the Linux `Graphics card` dropdown.
/// When the agent reports 2+ GPUs, offers `Automatic` plus each card (disambiguating duplicate
/// names by PCI bus ID). Otherwise falls back to the legacy `Discrete` / `Integrated` pair.
fn graphics_choices(graphics: &host::Graphics) -> (Vec<String>, Vec<String>, usize) {
    if graphics.cards.len() > 1 {
        let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for c in &graphics.cards {
            *counts.entry(c.name.as_str()).or_default() += 1;
        }
        let mut labels = vec!["Automatic".to_owned()];
        let mut values = vec!["auto".to_owned()];
        for c in &graphics.cards {
            let duplicate = counts.get(c.name.as_str()).copied().unwrap_or(0) > 1;
            let label = if duplicate { format!("{} ({})", c.name, c.id) } else { c.name.clone() };
            labels.push(label);
            values.push(c.id.clone());
        }
        let chosen = graphics.chosen.trim();
        let selected = if chosen.is_empty() || chosen.eq_ignore_ascii_case("auto") || chosen.eq_ignore_ascii_case("discrete") {
            0
        } else if chosen.eq_ignore_ascii_case("integrated") {
            graphics.cards.iter().position(|c| !c.discrete).map_or(0, |i| i + 1)
        } else {
            graphics
                .cards
                .iter()
                .position(|c| c.id.eq_ignore_ascii_case(chosen) || c.node == chosen)
                .map_or(0, |i| i + 1)
        };
        return (labels, values, selected);
    }
    let labels = GRAPHICS.iter().map(|g| g.1.to_owned()).collect();
    let values = GRAPHICS.iter().map(|g| g.0.to_owned()).collect();
    let selected = GRAPHICS.iter().position(|g| g.0 == graphics.chosen).unwrap_or(0);
    (labels, values, selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{GpuOption, Graphics};

    #[test]
    fn graphics_choices_disambiguates_duplicates_and_matches_modes() {
        let g = |chosen: &str| Graphics {
            two: true,
            chosen: chosen.into(),
            now: String::new(),
            cards: vec![
                GpuOption { id: "0000:01:00.0".into(), node: "/dev/dri/renderD128".into(), name: "RTX 4090".into(), discrete: true },
                GpuOption { id: "0000:0b:00.0".into(), node: "/dev/dri/renderD129".into(), name: "RTX 4090".into(), discrete: true },
                GpuOption { id: "0000:0e:00.0".into(), node: "/dev/dri/renderD130".into(), name: "Radeon 610M".into(), discrete: false },
            ],
        };
        let (labels, values, selected) = graphics_choices(&g("auto"));
        assert_eq!(labels, vec!["Automatic", "RTX 4090 (0000:01:00.0)", "RTX 4090 (0000:0b:00.0)", "Radeon 610M"]);
        assert_eq!(values, vec!["auto", "0000:01:00.0", "0000:0b:00.0", "0000:0e:00.0"]);
        assert_eq!(selected, 0);
        assert_eq!(graphics_choices(&g("discrete")).2, 0);
        assert_eq!(graphics_choices(&g("integrated")).2, 3);
        assert_eq!(graphics_choices(&g("0000:0B:00.0")).2, 2);
        assert_eq!(graphics_choices(&g("/dev/dri/renderD128")).2, 1);

        let legacy = Graphics { two: true, chosen: "integrated".into(), now: String::new(), cards: Vec::new() };
        let (labels, values, selected) = graphics_choices(&legacy);
        assert_eq!(labels, vec!["Discrete", "Integrated"]);
        assert_eq!(values, vec!["discrete", "integrated"]);
        assert_eq!(selected, 1);
    }
}
