//! The window: the shared pages with what only the Mac has in their places for it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AnyElement, App, AppContext, Context, IntoElement, ParentElement, Render, Styled, TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions, div, img, point, px, size};
use remoteman_host_ui::{self as shared, Act, Card, Do, Extras, Frame, Host, Look, Page, Permissions, Reach, look_of, short_key};
use remoteman_ui::app_window as ui;
use remoteman_ui::components::BtnKind;
use remoteman_ui::shell::TitleBarChrome;
use remoteman_ui::{CustomThemeColors, Palette, drive};
use serde_json::json;

use crate::mac::{self, Mac, PLACES, length, tell};

const SIZE: (f32, f32) = (920.0, 720.0);
const MIN_SIZE: (f32, f32) = (720.0, 480.0);
const MEGABITS: [u32; 9] = [0, 100, 80, 60, 40, 25, 15, 10, 5];

thread_local! {
    static WINDOW: RefCell<Option<WindowHandle<HostWindow>>> = const { RefCell::new(None) };
}

struct HostWindow {
    page: Page,
    look: Look,
    open_menu: Option<String>,
    news: Option<String>,
    /// Revoke… was pressed on the device with this fingerprint: its question is open.
    revoking: Option<String>,
    /// Install was pressed while a device is connected: its confirmation is open.
    installing_confirm: bool,
}

/// Where the window's look is kept, beside the host's own state.
fn state_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/remoteman-host")
}

pub fn is_open() -> bool {
    WINDOW.with(|w| w.borrow().is_some())
}

pub fn changed(cx: &mut App) {
    let Some(handle) = WINDOW.with(|w| *w.borrow()) else { return };
    if handle.update(cx, |_, _, cx| cx.notify()).is_err() {
        WINDOW.with(|w| *w.borrow_mut() = None);
        cx.set_activation_policy(gpui::ActivationPolicy::Accessory);
    }
}

pub fn show(page: Option<Page>, cx: &mut App) {
    if let Some(handle) = WINDOW.with(|w| *w.borrow()) {
        let shown = handle.update(cx, |view, window, cx| {
            if let Some(page) = page {
                view.page = page;
            }
            window.activate_window();
            cx.notify();
        });
        if shown.is_ok() {
            cx.set_activation_policy(gpui::ActivationPolicy::Regular);
            cx.activate(true);
            return;
        }
    }
    let look = Look::load(&state_dir());
    let bounds = gpui::Bounds::centered(None, size(px(SIZE.0), px(SIZE.1)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        titlebar: Some(TitlebarOptions { title: Some("remoteman host".into()), appears_transparent: true, traffic_light_position: Some(point(px(16.0), px(18.0))) }),
        app_owns_titlebar_drag: true,
        window_background: look_of(look).1.window_background(),
        ..Default::default()
    };
    let page = page.unwrap_or(Page::Sharing);
    cx.spawn(async move |cx| {
        let task = cx.update(|cx| {
            cx.open_window(options, move |window, cx| {
                cx.new(|cx| {
                    cx.observe_window_appearance(window, |_, window, _| window.refresh()).detach();
                    HostWindow { page, look, open_menu: None, news: None, revoking: None, installing_confirm: false }
                })
            })
        });
        match task.await {
            Ok(handle) => {
                WINDOW.with(|w| *w.borrow_mut() = Some(handle));
                cx.update(|cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        window.on_window_should_close(cx, |_, cx| {
                            WINDOW.with(|w| *w.borrow_mut() = None);
                            cx.set_activation_policy(gpui::ActivationPolicy::Accessory);
                            true
                        });
                    });
                    cx.set_activation_policy(gpui::ActivationPolicy::Regular);
                    cx.activate(true);
                });
            }
            Err(e) => eprintln!("remoteman-host: the window couldn't open: {e}"),
        }
    })
    .detach();
}

impl HostWindow {
    fn palette(&self, window: &Window) -> Palette {
        let (theme, backdrop, accent) = look_of(self.look);
        Palette::build(theme, accent, backdrop, &CustomThemeColors::default(), window.appearance())
    }

    /// What the owner did in the shared parts, as words for the Swift host.
    fn act(&mut self, what: Do, window: &mut Window, cx: &mut Context<Self>) {
        let message = match what {
            Do::Page(page) => {
                self.page = page;
                cx.notify();
                return;
            }
            Do::NewsClosed => {
                self.news = None;
                cx.notify();
                return;
            }
            Do::Menu(open) => {
                self.open_menu = open;
                cx.notify();
                return;
            }
            Do::Look(look) => {
                self.look = look;
                if let Err(e) = look.save(&state_dir()) {
                    eprintln!("remoteman-host: the look couldn't be kept: {e}");
                }
                window.set_background_appearance(look_of(look).1.window_background());
                cx.notify();
                return;
            }
            Do::Revoke(fingerprint) => {
                self.revoking = Some(fingerprint);
                cx.notify();
                return;
            }
            Do::Revoked(yes) => {
                let fingerprint = self.revoking.take();
                cx.notify();
                match fingerprint {
                    Some(fingerprint) if yes => json!({"do": "revoke", "fingerprint": fingerprint}),
                    _ => return,
                }
            }
            Do::Pair(on) => {
                // The pairing code is on Sharing, under the pairing row.
                if on {
                    self.page = Page::Sharing;
                    cx.notify();
                }
                json!({"do": "pair", "on": on})
            }
            Do::Share(on) => json!({"do": "share", "on": on}),
            Do::Disconnect => json!({"do": "disconnect"}),
            Do::Answer(yes) => json!({"do": "decide", "yes": yes}),
            Do::Clipboard(on) => json!({"do": "clipboard", "on": on}),
            Do::Files(on) => json!({"do": "files", "on": on}),
            Do::SecondDevice(value) => json!({"do": "secondDevice", "value": value}),
            Do::LockOnLeave(on) => json!({"do": "lockOnLeave", "on": on}),
            Do::Speakers(on) => json!({"do": "speakers", "on": on}),
            Do::Notify(on) => json!({"do": "notify", "on": on}),
            Do::Permit(fingerprint, permit, on) => json!({"do": "permit", "fingerprint": fingerprint, "what": permit.word(), "on": on}),
            Do::CopyFingerprint => json!({"do": "copyFingerprint"}),
            Do::EditRelay => json!({"do": "editRelay"}),
            Do::ClearRelay => json!({"do": "clearRelay"}),
            Do::CheckUpdates => json!({"do": "checkUpdates"}),
            Do::AutoUpdate(on) => json!({"do": "autoUpdate", "on": on}),
            Do::Install => {
                if mac::read().client.is_some() {
                    self.installing_confirm = true;
                    cx.notify();
                    return;
                }
                json!({"do": "installUpdate", "anyway": false})
            }
            Do::Installed(yes) => {
                self.installing_confirm = false;
                cx.notify();
                if yes {
                    json!({"do": "installUpdate", "anyway": true})
                } else {
                    return;
                }
            }
            // This host has no file sending.
            Do::SendFile => return,
        };
        tell(message);
    }

    /// A drop-down of the Mac's own: `pick` gets the choice.
    #[allow(clippy::too_many_arguments, reason = "a drop-down and what its choice does")]
    fn dropdown(&self, id: &str, name: &str, options: &[String], selected: usize, enabled: bool, pick: impl Fn(usize) + 'static, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let key = id.to_owned();
        let view = cx.entity().downgrade();
        let on_open = move |now: bool, window: &mut Window, cx: &mut App| {
            let key = key.clone();
            let _ = view.update(cx, |view, cx| {
                view.open_menu = if now { Some(key) } else { None };
                cx.notify();
            });
            window.refresh();
        };
        let on_pick = move |i: usize, window: &mut Window, _: &mut App| {
            if i != selected {
                pick(i);
            }
            window.refresh();
        };
        ui::dropdown(id, name, options, selected, enabled, self.open_menu.as_deref() == Some(id), p, on_open, on_pick)
    }
}

/// A switch that tells the host `{"do": what, "on": …}`.
fn switch(id: &str, name: &str, on_now: bool, enabled: bool, what: &'static str, p: &Palette) -> AnyElement {
    ui::switch(id, name, on_now, enabled, p, move |on: bool, _: &mut Window, _: &mut App| tell(json!({"do": what, "on": on})))
}

/// A button that tells the host `{"do": what}`.
fn button(id: &str, label: &str, kind: BtnKind, enabled: bool, what: &'static str, p: &Palette) -> AnyElement {
    ui::button(id, label, kind, enabled, p, move |_: &gpui::ClickEvent, _: &mut Window, _: &mut App| tell(json!({"do": what})))
}

impl Render for HostWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drive::begin_frame();
        let mac = mac::read();
        let p = self.palette(window);
        let act: Act = {
            let view = cx.entity().downgrade();
            Rc::new(move |what, window, cx| {
                let _ = view.update(cx, |view, cx| view.act(what, window, cx));
            })
        };
        // A device that has gone is no longer asked about.
        if self.revoking.as_ref().is_some_and(|fp| !mac.devices.iter().any(|d| d.fingerprint == *fp)) {
            self.revoking = None;
        }
        if mac.client.is_none() || mac.update.as_ref().and_then(|u| u.newer.as_ref()).is_none() {
            self.installing_confirm = false;
        }
        let host = host_of(&mac);
        let dialog = match (&mac.pending, &self.revoking, self.installing_confirm) {
            (Some(pending), _, _) => Some(shared::Dialog::Pair { name: pending.name.clone(), code: pending.code.clone(), key: (!pending.fingerprint.is_empty()).then(|| short_key(&pending.fingerprint)) }),
            (None, Some(fp), _) => mac.devices.iter().find(|d| d.fingerprint == *fp).map(|d| shared::Dialog::Revoke { name: d.name.clone() }),
            (None, None, true) => mac.client.as_ref().zip(mac.update.as_ref().and_then(|u| u.newer.as_ref())).map(|(c, newer)| shared::Dialog::Install { newer: newer.clone(), device: c.name.clone() }),
            _ => None,
        };
        let mut frame = Frame {
            host: &host,
            page: self.page,
            look: self.look,
            open_menu: self.open_menu.as_deref(),
            news: self.news.as_deref(),
            dialog: dialog.as_ref(),
            extras: self.extras(&mac, &p, cx),
        };
        let titlebar = shared::title_bar(&frame, &act, &TitleBarChrome::macos(window.is_fullscreen()), &p);
        let body = shared::body(&mut frame, &act, &p);
        let over = shared::overlays(&mut frame, &act, &p);
        drive::end_frame();
        div().size_full().relative().text_color(p.text).flex().flex_col().child(titlebar).child(body).children(over)
    }
}

/// What the state is called and a line or two more: the window's status row, and the first lines
/// of the menu-bar menu.
pub fn status() -> (String, Vec<String>) {
    host_of(&mac::read()).status.unwrap_or_default()
}

/// What the window shows of the host, in the words every host's window uses.
fn host_of(mac: &Mac) -> Host {
    let mut h = Host::asking("Mac", mac.name.clone());
    h.settable = true;
    h.about = format!(
        "Version {}. Shares this Mac's screen with your paired devices. Closing this window leaves it sharing as it is; the icon in the menu bar has the rest.",
        if mac.version.is_empty() { env!("CARGO_PKG_VERSION") } else { &mac.version }
    );
    h.reach = match (&mac.start_error, mac.sharing) {
        (Some(why), _) => Reach::Down { pill: "Sharing couldn't start".into(), title: "Sharing couldn't start".into(), words: shared::sentence(why), startable: true },
        (None, true) => Reach::Sharing,
        (None, false) => Reach::Paused,
    };
    h.status = Some(match (&mac.client, mac.sharing) {
        (_, false) if let Some(why) = &mac.start_error => ("Sharing couldn't start".into(), vec![shared::sentence(why)]),
        (Some(c), _) => {
            let mut lines = vec![format!("Connected for {}", length(c.seconds)), format!("{}, {} × {} at {} Hz", PLACES[c.placement.min(2)], c.width, c.height, c.refresh)];
            lines.push(if mac.megabits_now > 0 { format!("HEVC 10-bit, {} Mb/s", mac.megabits_now) } else { "HEVC 10-bit".into() });
            (format!("{} is connected", c.name), lines)
        }
        (None, true) if !mac.screen_recording => ("Devices are refused".into(), vec!["Screen Recording isn't allowed yet. See Permissions below.".into()]),
        (None, true) => ("Ready".into(), vec!["No device is connected. Paired devices can connect while you are logged in.".into()]),
        (None, false) => ("Paused".into(), vec!["No device can connect".into()]),
    });
    h.host_line = match (&mac.start_error, mac.sharing) {
        (Some(why), _) => shared::sentence(why),
        (None, true) => format!("Running, listening on port {}", if mac.port.is_empty() { "7791" } else { &mac.port }),
        (None, false) => "Paused: no device can connect".into(),
    };
    h.connected = mac.client.is_some();
    h.pairing = mac.pairing;
    h.devices = mac.sharing.then(|| {
        mac.devices
            .iter()
            .map(|d| shared::Device {
                name: d.name.clone(),
                fingerprint: d.fingerprint.clone(),
                connected: d.connected,
                joined: false,
                view_only: !d.input,
                permissions: Some(Permissions { input: d.input, clipboard: d.clipboard, files: d.files, sound: d.sound, mic: d.mic, camera: d.camera }),
            })
            .collect()
    });
    h.clipboard = Some(mac.clipboard);
    h.files = Some(mac.files);
    h.second_device = Some(mac.second_device.min(2));
    h.lock_on_leave = Some(mac.lock_on_leave);
    h.speakers = Some(mac.speakers);
    h.notify = Some(mac.notify);
    h.connections = Some(mac.connections.clone());
    if mac.sharing && !mac.address.is_empty() {
        h.address = Some(if mac.addresses.is_empty() { mac.address.clone() } else { format!("{}  ·  also {}", mac.address, mac.addresses.join(", ")) });
    }
    h.fingerprint = (!mac.fingerprint.is_empty()).then(|| mac.fingerprint.clone());
    h.update = mac.update.as_ref().map(|u| shared::Update {
        version: u.version.clone(),
        mode: u.mode.clone(),
        said: u.said,
        state: u.state.clone(),
        words: u.words.clone(),
        newer: u.newer.clone(),
        can_install: u.can_install,
        why_not: u.why_not.clone(),
    });
    h
}

impl HostWindow {
    /// What only the Mac has, in the shared pages' places for it.
    fn extras(&self, mac: &Mac, p: &Palette, cx: &mut Context<Self>) -> Extras {
        let mut extras = Extras::default();

        // The pairing code, under the pairing row, while pairing is open.
        if mac.pairing || mac.paired_just_now {
            let mut code = Card::new(Some("Pair with the camera"));
            if mac.pairing {
                let left = mac.pairing_left.map(|s| format!(" Pairing closes in {}:{:02}.", s / 60, s % 60)).unwrap_or_default();
                let words = format!("In remoteman on an iPad or iPhone, tap the plus button and point the camera at this code. Or add this Mac by its address there.{left}");
                code.row("Scan this code", Some(&words), None);
                if let Some(path) = &mac.qr {
                    code.add(div().pb(px(12.0)).flex().justify_center().child(div().p(px(10.0)).rounded(px(12.0)).bg(gpui::white()).child(img(PathBuf::from(path)).size(px(200.0)))).into_any_element());
                }
            } else {
                code.row("A device was paired", Some("Pairing has closed."), None);
            }
            extras.sharing.push(code);
        }

        let mut permissions = Card::new(Some("Permissions"));
        let allowed = |yes: bool, id: &str, what: &'static str| if yes { shared::value("Allowed", p) } else { button(id, "Open System Settings…", BtnKind::Primary, true, what, p) };
        if !mac.screen_recording && mac.screen_recording_asked {
            // macOS may let the app record only once it has opened again.
            let reopen = div()
                .flex()
                .gap(px(8.0))
                .child(button("screen-recording", "Open System Settings…", BtnKind::Secondary, true, "screenRecording", p))
                .child(button("reopen", "Reopen remoteman host", BtnKind::Primary, true, "reopen", p))
                .into_any_element();
            permissions.row(
                "Screen Recording",
                Some("To send this Mac's picture to your devices. Once it's switched on in System Settings, reopen remoteman host for it to take effect"),
                Some(reopen),
            );
        } else {
            permissions.row("Screen Recording", Some("To send this Mac's picture to your devices"), Some(allowed(mac.screen_recording, "screen-recording", "screenRecording")));
        }
        permissions.row("Accessibility", Some("To pass on the keyboard, pointer and touch from your devices"), Some(allowed(mac.accessibility, "accessibility", "accessibility")));
        extras.sharing.push(permissions);

        let mut this_app = Card::new(Some("This app"));
        let words = if mac.open_at_login_note.is_empty() { "So that this Mac is shared again after a restart, once you (or automatic login) have logged in" } else { &mac.open_at_login_note };
        this_app.row("Open remoteman host when you log in", Some(words), Some(switch("open-at-login", "Open remoteman host when you log in", mac.open_at_login, true, "openAtLogin", p)));
        this_app.row(
            "Show this Mac to devices on this network",
            Some("A device looking for computers lists this Mac by name and can wake it. Off, a device is paired by typing this Mac's address"),
            Some(switch("advertise", "Show this Mac to devices on this network", mac.advertise, true, "advertise", p)),
        );
        extras.sharing.push(this_app);

        let mut place = Card::new(Some("Where a device's display sits"));
        for (i, name) in PLACES.iter().enumerate() {
            let on_now = mac.placements.get(i).copied().unwrap_or(true);
            let words = ["Beside this Mac's own screens", "The device becomes the main display and the others stay on", "This Mac's own screens are off while the device is connected, so nobody in the room sees the desktop"][i];
            let toggled = move |on: bool, _: &mut Window, _: &mut App| tell(json!({"do": "placement", "place": i, "on": on}));
            // One place always stays allowed.
            let last = on_now && mac.placements.iter().filter(|a| **a).count() <= 1;
            place.row(&format!("Devices may choose: {name}"), Some(words), Some(ui::switch(&format!("place-{i}"), &format!("Devices may choose {name}"), on_now, !last, p, toggled)));
        }
        let places: Vec<String> = PLACES.iter().map(|s| s.to_string()).collect();
        let otherwise = self.dropdown("otherwise", "Otherwise", &places, mac.default_placement.min(2), true, |i| tell(json!({"do": "defaultPlacement", "value": i})), p, cx);
        place.row("Otherwise", Some("Where a device goes when it asks for a place you don't allow. A change applies to the next connection"), Some(otherwise));
        extras.sharing.push(place);

        let mut picture = Card::new(Some("Picture"));
        let rates: Vec<String> = MEGABITS.iter().map(|m| if *m == 0 { "Automatic".to_string() } else { format!("{m} Mb/s") }).collect();
        let chosen = MEGABITS.iter().position(|m| *m == mac.megabits).unwrap_or(0);
        let rate = self.dropdown("bitrate", "Bitrate limit", &rates, chosen, true, |i| tell(json!({"do": "megabits", "value": MEGABITS[i]})), p, cx);
        picture.row("Bitrate limit", Some("The most this Mac sends. A device can ask for less, never for more"), Some(rate));
        let encoder = if mac.has444 {
            "HEVC 4:2:0, or 4:4:4 when a device asks for sharp text. This Mac has no AV1 encoder"
        } else {
            "HEVC 4:2:0 to every device. This Mac's hardware encoder has no 4:4:4, so sharp text isn't offered here"
        };
        picture.row("Encoder", Some(encoder), Some(shared::value("HEVC, hardware", p)));
        picture.row("10-bit colour", Some("Off, the picture is sent with 8 bits a colour. Applies from the next connection"), Some(switch("ten-bit", "10-bit colour", mac.ten_bit, true, "tenBit", p)));
        extras.sharing.push(picture);

        let mut devices_own = Card::new(Some("A device's microphone and camera"));
        let note = |i: &mac::Installed, installed: &str, not: &str| if i.note.is_empty() { (if i.installed { installed } else { not }).to_owned() } else { i.note.clone() };
        let mic = note(&mac.microphone, "\"remoteman Microphone\" is installed. Apps on this Mac can pick it while a device has its microphone on", "Installs \"remoteman Microphone\", a sound driver. macOS asks for your password, and sound on this Mac stops for a moment");
        devices_own.row("Use a device's microphone on this Mac", Some(&mic), Some(button("microphone", if mac.microphone.installed { "Remove…" } else { "Install…" }, BtnKind::Secondary, true, "microphone", p)));
        let camera = note(&mac.camera, "\"remoteman Camera\" is installed. Apps on this Mac can pick it while a device has its camera on", "Installs \"remoteman Camera\". macOS asks you to allow it once. remoteman host has to be in the Applications folder");
        devices_own.row("Use a device's camera on this Mac", Some(&camera), Some(button("camera", if mac.camera.installed { "Remove…" } else { "Install…" }, BtnKind::Secondary, true, "camera", p)));
        extras.devices_end.push(devices_own);

        let mut locked = Card::new(Some("When this Mac is locked or nobody is logged in"));
        let working = mac.unattended && !mac.unattended_stale;
        let words = if !mac.unattended_note.is_empty() {
            mac.unattended_note.clone()
        } else if mac.unattended_stale {
            "Not working: the password was kept by another copy of remoteman host, and this one may not read it. Turn it on again with this Mac's login password".into()
        } else if working {
            "On. A paired device that connects while this Mac is locked is let straight in to your desktop. Anyone holding a paired device can then get into this Mac, so revoke a device you lose".into()
        } else {
            "Asks once for this Mac's login password, which stays on this Mac and is used only when a paired device connects".into()
        };
        locked.row("Unlock for paired devices", Some(&words), Some(button("unattended", if working { "Turn off…" } else { "Turn on…" }, BtnKind::Secondary, true, if working { "unattendedOff" } else { "unattendedOn" }, p)));
        let words = if mac.login_window {
            "On. A paired device that connects while this Mac shows its login window is logged in as you, and reaches your desktop a few seconds later"
        } else {
            "After a log out, or a restart without automatic login. Installs a small helper that macOS runs at the login window; macOS asks for an administrator's password"
        };
        locked.row(
            "Log in for paired devices when nobody is logged in",
            Some(words),
            Some(switch("login-window", "Log in for paired devices when nobody is logged in", mac.login_window, working, "loginWindow", p)),
        );
        extras.devices_end.push(locked);

        if !mac.notify_note.is_empty() {
            extras.about.push(("Notifications".into(), Some(mac.notify_note.clone())));
        }
        extras
    }
}
