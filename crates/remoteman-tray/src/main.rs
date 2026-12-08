//! `remoteman-tray`: the Linux host's face for its owner.
//!
//!     remoteman-tray [--background] [--page sharing|devices|about] [--shot FILE.png [--after SECONDS]]
//!
//! An icon in the top bar (where the desktop shows such icons) with a menu that says how
//! things stand and holds the few things done often, and a window with the paired devices and
//! the switches. The host itself is a user service; this program starts and stops it and talks
//! to it (see host.rs), so the computer stays shared when this program is closed or fails, and
//! opening it never starts sharing by itself.
//!
//! Where the whole-computer host is installed, its daemon looks for updates and installs them
//! (crates/remoteman-daemon/src/updater.rs); this program shows how they stand, with Check Now,
//! Install and the switch to install them by themselves. The install keeps the AppImage beside
//! the programs, and this program runs from that copy whenever it isn't older than this one
//! (`better_appimage`): opened from another AppImage it moves there at once, and when an update
//! has replaced the copy it moves to the new one. So the app is updated with the host.
//!
//! `--background` starts with the icon only (for starting at login). `--shot` saves a picture
//! of the window and leaves, for checking it without a person; `REMOTEMAN_HOST_SOCKET` and
//! `REMOTEMAN_HOST_UNIT` point it at a host other than the everyday one, and
//! `REMOTEMAN_NO_SWITCH` keeps it in the AppImage it was opened from.

mod host;

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::rc::Rc;
use std::sync::mpsc;

use adw::prelude::*;
use gtk::{glib, graphene};
use host::{Device, State};
use ksni::blocking::TrayMethods;

/// Write a line to stdout without panicking when the reader is gone (e.g. launched from an
/// AppImage manager whose pipe closed).
fn say(args: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stdout(), "{args}");
}

/// The same for stderr.
fn say_err(args: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "{args}");
}

/// Where this program keeps its own two choices (the host's are the host's).
fn state_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    base.join("remoteman")
}

/// The entry that opens this program, icon only, when its owner signs in.
fn autostart() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("autostart/dev.remoteman.Host.desktop")
}

/// The AppImage this program was started from, if it was.
fn appimage() -> Option<std::path::PathBuf> {
    std::env::var_os("APPIMAGE").map(std::path::PathBuf::from)
}

/// Where the whole-computer install keeps its programs (scripts/install-daemon.sh).
const INSTALLED: &str = "/usr/local/lib/remoteman";

/// Whether the whole-computer host is installed.
fn installed() -> bool {
    std::path::Path::new("/etc/systemd/user/remoteman-agent.service").exists()
}

/// How to move from SDDM to Plasma Login (as scripts/install-daemon.sh says it too).
const SWITCH_TO_PLASMA_LOGIN: &str = "To switch to Plasma Login, install it (on Arch, the package plasma-login-manager), then run sudo systemctl disable sddm and sudo systemctl enable plasmalogin, and restart the computer.";

/// What this computer's login manager is, when the whole-computer host can't work with it: it
/// needs GDM or Plasma Login (scripts/install-daemon.sh), and anything else (SDDM, say) is said.
fn unsupported_login_manager() -> Option<String> {
    let name = match std::fs::read_link("/etc/systemd/system/display-manager.service") {
        Ok(target) => target.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        Err(_) => String::new(),
    };
    match name.as_str() {
        "gdm" | "plasmalogin" => None,
        "" => Some("this computer has none that systemd starts.".to_owned()),
        // KDE's own login screen replaces SDDM: how to switch is said too.
        "sddm" => Some(format!("this computer's is SDDM. {SWITCH_TO_PLASMA_LOGIN}")),
        "lightdm" => Some("this computer's is LightDM.".to_owned()),
        _ => Some(format!("this computer's is {name}.")),
    }
}

/// Which version the whole-computer host is: the `version` file the install leaves beside its
/// programs (scripts/install-daemon.sh, from the AppImage). `None`: an install from before
/// there was one, so older than this app, or one made from a build of the source.
fn installed_version() -> Option<String> {
    std::fs::read_to_string(std::path::Path::new(INSTALLED).join("version")).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Whether version `a` comes before version `b`: numbers between dots, compared as numbers
/// (0.1.9 before 0.1.10), a missing one as 0. A version that isn't such numbers comes first.
fn version_before(a: &str, b: &str) -> bool {
    let parse = |v: &str| v.split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<u64>>>();
    match (parse(a), parse(b)) {
        (Some(a), Some(b)) => {
            let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
            (0..a.len().max(b.len())).map(|i| at(&a, i).cmp(&at(&b, i))).find(|o| o.is_ne()) == Some(std::cmp::Ordering::Less)
        }
        (None, Some(_)) => true,
        _ => false,
    }
}

/// Whether the whole-computer host is older than this app, so that installing it again from
/// this AppImage brings it up to date. Never when it is the same version or a newer one: this
/// AppImage would put an older host in its place. (Replacing the AppImage doesn't change what
/// was copied to the system; nothing but installing again does.)
fn installed_older() -> bool {
    installed() && installed_version().is_none_or(|v| version_before(&v, env!("CARGO_PKG_VERSION")))
}

/// The AppImage the whole-computer install keeps beside its programs (scripts/install-daemon.sh),
/// which the daemon's updates replace with the new one.
fn installed_appimage() -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(INSTALLED).join("remoteman-host.AppImage");
    (installed() && path.is_file()).then_some(path)
}

/// The AppImage this program should run from instead of the one it was opened from: the
/// whole-computer install's, unless that is older than this program (then this one offers to
/// update the install instead). Run from that copy already, only once an update has replaced it.
fn better_appimage() -> Option<std::path::PathBuf> {
    let own = appimage()?;
    let theirs = installed_appimage()?;
    let version = installed_version()?;
    let this = env!("CARGO_PKG_VERSION");
    if version_before(&version, this) {
        return None;
    }
    let same = own.canonicalize().ok() == theirs.canonicalize().ok();
    (!same || version_before(this, &version)).then_some(theirs)
}

/// Start `appimage` in this program's place, as if opened anew: without what this AppImage put
/// into the environment for itself (its folders, and its libraries where the computer lacks
/// them), and without its open files. The AppImage runtime hands this program a pipe and a
/// handle on its mount's folder, and keeps the mount up while they are open anywhere: passed on,
/// the old AppImage would stay mounted for as long as the new one runs.
fn command_for(appimage: &std::path::Path) -> std::process::Command {
    let fds: Vec<i32> = std::fs::read_dir("/proc/self/fd").map(|dir| dir.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|&fd| fd > 2).collect()).unwrap_or_default();
    for fd in fds {
        // SAFETY: only the flag that closes it in a program started from here is set; a number
        // that was the listing's own (closed by now) is refused, which is fine.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let mut command = std::process::Command::new(appimage);
    let ours = |part: &str| std::env::var("APPDIR").is_ok_and(|dir| !dir.is_empty() && part.starts_with(&dir)) || part.contains("/remoteman-libs-");
    for name in ["LD_LIBRARY_PATH", "GSETTINGS_SCHEMA_DIR", "XDG_DATA_DIRS"] {
        if let Ok(value) = std::env::var(name) {
            let kept: Vec<&str> = value.split(':').filter(|p| !p.is_empty() && !ours(p)).collect();
            if kept.is_empty() { command.env_remove(name) } else { command.env(name, kept.join(":")) };
        }
    }
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "REMOTEMAN_TRAY_AFTER"] {
        command.env_remove(name);
    }
    command
}

/// Started by a program that moved here (`REMOTEMAN_TRAY_AFTER`, its process): only one of this
/// program runs at a time, so wait for it to have gone (a few seconds at most).
fn wait_for_the_one_before() {
    let Some(pid) = std::env::var("REMOTEMAN_TRAY_AFTER").ok().and_then(|p| p.parse::<u32>().ok()) else { return };
    // SAFETY: the variable is read once, here, before any thread starts.
    unsafe { std::env::remove_var("REMOTEMAN_TRAY_AFTER") };
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while proc.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A host's words as a sentence: a capital first, a full stop last.
fn sentence(words: &str) -> String {
    let mut chars = words.trim().chars();
    let mut out: String = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    out.push_str(chars.as_str());
    if !out.is_empty() && !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

fn set_autostart(on: bool) -> std::io::Result<()> {
    let path = autostart();
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    // Run from an AppImage, this program's own file is inside a mount that is gone at the
    // next sign-in: the AppImage is what to start, the whole-computer install's where that is
    // the one to run from (its updates keep it up to date).
    let program = match appimage() {
        Some(appimage) => better_appimage().unwrap_or(appimage),
        None => std::env::current_exe()?,
    };
    std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new("/")))?;
    std::fs::write(path, format!("[Desktop Entry]\nType=Application\nName=Remoteman Host\nComment=The icon in the top bar for this computer's sharing\nExec=\"{}\" --background\nIcon=dev.remoteman.Host\nX-GNOME-Autostart-enabled=true\n", program.display()))
}

/// Whether its owner wants to be told when a device connects. Off until asked for.
fn notifies() -> bool {
    state_dir().join("tray-notify").exists()
}

fn set_notifies(on: bool) -> std::io::Result<()> {
    let path = state_dir().join("tray-notify");
    if on {
        std::fs::create_dir_all(state_dir())?;
        std::fs::write(path, "on\n")
    } else {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// What gets a paired device in while this computer is locked: as the host says it, and as
/// the window does.
/// The graphics card choices, as the host takes them and as they are shown.
const GRAPHICS: [(&str, &str); 2] = [("discrete", "Discrete"), ("integrated", "Integrated")];
const GRAPHICS_SAID: &str = "The card that encodes the picture. Discrete is faster; integrated saves battery. A change applies when sharing next starts.";

const UNLOCKS: [(&str, &str); 3] = [("off", "Can't get in"), ("password", "Gets in with my password"), ("key", "Gets in without a password")];

/// What the icon's menu asks of the program.
enum Cmd {
    Open,
    Pair,
    Send,
    Disconnect,
    Pause,
    Resume,
    Quit,
}

/// The icon in the top bar and its menu. The desktop draws the menu, so it opens where the
/// icon is.
struct Icon {
    state: State,
    name: String,
    tx: mpsc::Sender<Cmd>,
}

/// What a state is called, and a line or two more: the menu's first lines and the window's
/// status row.
fn words(state: &State, name: &str) -> (String, Vec<String>) {
    match state {
        State::Sharing { client: Some(c), .. } => {
            let place = match c.placement.as_str() {
                "main" => "Main display",
                "only" => "Only display",
                _ => "Extra display",
            };
            (
                "A device is connected".into(),
                vec![
                    format!("{} · connected {}", c.name, host::ago(c.since)),
                    format!("{} × {} at {} Hz · {place}", c.width, c.height, c.refresh),
                    format!("{}{}", c.picture, if c.sound { " · sound on" } else { "" }),
                ],
            )
        }
        State::Sharing { pairing: true, .. } => ("Pairing is open".into(), vec!["The next new device to connect is paired, then pairing closes.".into()]),
        State::Sharing { .. } => ("No device is connected".into(), vec![format!("Paired devices can connect while {name} is on.")]),
        State::Paused => (format!("Not sharing {name}"), vec!["No device can connect until you turn it on. Paired devices stay paired.".into()]),
        State::Failed(why) => ("Sharing couldn't start".into(), vec![why.clone()]),
    }
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "dev.remoteman.Host".into()
    }

    fn title(&self) -> String {
        "remoteman".into()
    }

    /// One shape for each way things can stand: the desktop recolours these icons, so colour
    /// can't tell them apart.
    fn icon_name(&self) -> String {
        match &self.state {
            State::Sharing { client: Some(_), .. } => "dev.remoteman.Host-connected-symbolic",
            State::Sharing { .. } => "dev.remoteman.Host-symbolic",
            State::Paused => "dev.remoteman.Host-paused-symbolic",
            State::Failed(_) => "dev.remoteman.Host-failed-symbolic",
        }
        .into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let (title, lines) = words(&self.state, &self.name);
        ksni::ToolTip { title: format!("remoteman: {title}"), description: lines.join("\n"), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(Cmd::Open);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};
        let line = |text: String| MenuItem::Standard(StandardItem { label: text.replace('_', "__"), enabled: false, ..Default::default() });
        let act = |text: &str, cmd: fn() -> Cmd| MenuItem::Standard(StandardItem { label: text.into(), activate: Box::new(move |icon: &mut Self| drop(icon.tx.send(cmd()))), ..Default::default() });
        let (title, lines) = words(&self.state, &self.name);
        let mut menu = vec![line(title)];
        menu.extend(lines.into_iter().map(line));
        menu.push(MenuItem::Separator);
        let sharing = matches!(self.state, State::Sharing { .. });
        if matches!(self.state, State::Sharing { client: Some(_), .. }) {
            if matches!(self.state, State::Sharing { files: true, .. }) {
                menu.push(act("Send a File to the Device…", || Cmd::Send));
            }
            menu.push(act("Disconnect", || Cmd::Disconnect));
        }
        menu.push(if sharing { act("Pause Sharing", || Cmd::Pause) } else { act("Resume Sharing", || Cmd::Resume) });
        if sharing {
            menu.push(act("Pair a Device…", || Cmd::Pair));
        }
        menu.push(act("Settings…", || Cmd::Open));
        menu.push(MenuItem::Separator);
        // Said as what it does: with the icon gone nothing would show that the computer is
        // shared, so leaving ends the sharing too.
        menu.push(act(if sharing { "Stop Sharing and Quit" } else { "Quit" }, || Cmd::Quit));
        menu
    }
}

struct Ui {
    app: adw::Application,
    window: adw::ApplicationWindow,
    stack: adw::ViewStack,
    toasts: adw::ToastOverlay,
    name: String,
    share: adw::SwitchRow,
    status: adw::ActionRow,
    disconnect: gtk::Button,
    pairing: adw::Banner,
    pair: adw::ButtonRow,
    devices: adw::PreferencesGroup,
    rows: RefCell<Vec<gtk::Widget>>,
    clipboard: adw::SwitchRow,
    files: adw::SwitchRow,
    unlock: adw::ComboRow,
    graphics: adw::ComboRow,
    address: adw::ActionRow,
    key: adw::ActionRow,
    /// The widgets are being set from the host's state, not by the person.
    setting: Cell<bool>,
    shown: RefCell<Option<State>>,
    icon: RefCell<Option<ksni::blocking::Handle<Icon>>>,
    /// The question about a device that waits to be paired, while it is asked.
    asking: RefCell<Option<adw::AlertDialog>>,
    updates: adw::PreferencesGroup,
    /// A newer host, with Install.
    notice: adw::ActionRow,
    install_update: gtk::Button,
    version: adw::ActionRow,
    check: gtk::Button,
    auto_update: adw::SwitchRow,
    /// The updates as last shown, and the version last told of in a notification.
    shown_update: RefCell<Option<host::Update>>,
    told_update: RefCell<Option<String>>,
    /// This program is giving way to the whole-computer install's AppImage.
    moving: Cell<bool>,
}

impl Ui {
    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    /// Ask the running host for something and show the new state at once.
    fn tell(self: &Rc<Self>, line: &str) {
        match host::ask(line).as_deref() {
            Some("ok") => {}
            Some(other) => self.toast(other),
            None => self.toast("The host isn't running"),
        }
        self.refresh();
    }

    fn open(&self, page: &str) {
        self.stack.set_visible_child_name(page);
        self.window.present();
    }

    /// Read how things stand and show it, in the window and in the icon's menu.
    fn refresh(self: &Rc<Self>) {
        let state = host::state();
        self.show_update(host::update());
        if self.shown.borrow().as_ref() == Some(&state) {
            return;
        }
        // A device that wasn't connected a moment ago is now. Not at this program's start: a
        // device already connected then is no news.
        let device = |s: &State| if let State::Sharing { client: Some(c), .. } = s { Some((c.name.clone(), c.since)) } else { None };
        if let (Some(before), Some((name, since))) = (self.shown.borrow().as_ref(), device(&state)) {
            if device(before).is_none_or(|b| b.1 != since) && notifies() {
                let note = gtk::gio::Notification::new(&format!("{name} connected"));
                note.set_body(Some(&format!("It is using {} now.", self.name)));
                self.app.send_notification(Some("device"), &note);
                say(format_args!("notified: {name} connected"));
            }
        }
        // A new device waits for a yes or no: ask, with the code it should be showing. The
        // question goes when it has been answered here or elsewhere, or its time is up.
        let pending = |s: &State| if let State::Sharing { pending, .. } = s { pending.clone() } else { None };
        let (was, now) = (self.shown.borrow().as_ref().and_then(pending), pending(&state));
        if was != now {
            // (Taken out first: closing it calls the answer's handler, which looks here too.)
            let old = self.asking.borrow_mut().take();
            if let Some(old) = old {
                old.force_close();
            }
            if let Some(device) = now {
                let name = if device.name.is_empty() { "A device".to_owned() } else { device.name.clone() };
                let ask = adw::AlertDialog::builder()
                    .heading(format!("Pair with {name}?"))
                    .body(format!("It wants to use this computer. It should be showing this code:\n\n{}\n\nDecline if it shows another code, or if you didn't start this.", device.code))
                    .close_response("decline")
                    .default_response("decline")
                    .build();
                ask.add_responses(&[("decline", "Decline"), ("pair", "Pair")]);
                ask.set_response_appearance("pair", adw::ResponseAppearance::Suggested);
                ask.connect_response(None, {
                    let ui = self.clone();
                    move |_, response| {
                        // (Closed by this program because it was settled elsewhere: nothing to say.)
                        if ui.asking.borrow_mut().take().is_some() {
                            ui.tell(if response == "pair" { "pair accept" } else { "pair decline" });
                        }
                    }
                });
                self.open("devices");
                ask.present(Some(&self.window));
                *self.asking.borrow_mut() = Some(ask);
                let note = gtk::gio::Notification::new(&format!("{name} wants to pair"));
                note.set_body(Some(&format!("Its code should be {}. Answer in Remoteman Host.", device.code)));
                self.app.send_notification(Some("pair"), &note);
                say(format_args!("asking: pair with {name}? code {}", device.code));
            }
        }
        // The device answered for a file sent to it.
        let sent = |s: &State| if let State::Sharing { sent, .. } = s { Some(sent.clone()) } else { None };
        if let (Some(before), Some(now)) = (self.shown.borrow().as_ref().and_then(sent), sent(&state)) {
            if now.answered > before.answered {
                let note = gtk::gio::Notification::new(if now.ok { "The device has the file" } else { "The file didn't reach the device" });
                note.set_body(Some(&now.said));
                self.app.send_notification(Some("file"), &note);
                self.toast(&if now.ok { format!("The device has the file: {}", now.said) } else { format!("The file didn't reach the device: {}", now.said) });
            }
        }
        if let Some(icon) = self.icon.borrow().as_ref() {
            let for_icon = state.clone();
            icon.update(move |i| i.state = for_icon);
        }
        self.setting.set(true);
        let (title, lines) = words(&state, &self.name);
        self.status.set_title(&title);
        self.status.set_subtitle(&lines.join("\n"));
        let sharing = matches!(state, State::Sharing { .. });
        self.share.set_active(sharing);
        self.share.set_subtitle(&if sharing { format!("Sharing {}. Paired devices can connect while it is on.", self.name) } else { "Off: no device can connect.".to_owned() });
        self.disconnect.set_visible(matches!(state, State::Sharing { client: Some(_), .. }));
        for row in self.rows.borrow_mut().drain(..) {
            self.devices.remove(&row);
        }
        let none = |text: &str| adw::ActionRow::builder().title(text).sensitive(false).build();
        match &state {
            State::Sharing { fingerprint, port, pairing, clipboard, files, unlock, devices, graphics, .. } => {
                self.graphics.set_visible(graphics.two);
                self.graphics.set_sensitive(true);
                self.graphics.set_selected(GRAPHICS.iter().position(|g| g.0 == graphics.chosen).unwrap_or(0) as u32);
                self.graphics.set_subtitle(&if graphics.now.is_empty() { GRAPHICS_SAID.to_owned() } else { format!("{GRAPHICS_SAID} Now: {}.", graphics.now) });
                self.unlock.set_sensitive(true);
                self.unlock.set_selected(UNLOCKS.iter().position(|u| u.0 == unlock).unwrap_or(0) as u32);
                self.pairing.set_revealed(*pairing);
                self.pair.set_sensitive(!pairing);
                self.clipboard.set_sensitive(true);
                self.files.set_sensitive(true);
                self.clipboard.set_active(*clipboard);
                self.files.set_active(*files);
                let (name, ip) = host::reach(*port);
                self.address.set_subtitle(&if ip.is_empty() { name } else { format!("{name}  ·  also {ip}") });
                self.key.set_subtitle(&host::short_key(fingerprint));
                if devices.is_empty() {
                    let row = none("No device is paired yet");
                    self.devices.add(&row);
                    self.rows.borrow_mut().push(row.upcast());
                }
                for device in devices {
                    let row = self.device_row(device);
                    self.devices.add(&row);
                    self.rows.borrow_mut().push(row.upcast());
                }
            }
            _ => {
                self.pairing.set_revealed(false);
                self.pair.set_sensitive(false);
                self.clipboard.set_sensitive(false);
                self.files.set_sensitive(false);
                self.unlock.set_sensitive(false);
                self.graphics.set_sensitive(false);
                self.address.set_subtitle("Shown while sharing is on");
                self.key.set_subtitle("Shown while sharing is on");
                let row = none("Shown while sharing is on");
                self.devices.add(&row);
                self.rows.borrow_mut().push(row.upcast());
            }
        }
        self.setting.set(false);
        *self.shown.borrow_mut() = Some(state);
    }

    /// Show how the whole-computer host's updates stand, tell of a newer one or of an update
    /// that has installed (once each), and move to the install's AppImage once an update has
    /// brought it past this program.
    fn show_update(self: &Rc<Self>, update: Option<host::Update>) {
        if *self.shown_update.borrow() == update {
            return;
        }
        let daemon_changed = self.shown_update.borrow().as_ref().map(|u| u.version.clone()) != update.as_ref().map(|u| u.version.clone());
        *self.shown_update.borrow_mut() = update.clone();
        if daemon_changed && let Some(better) = better_appimage() {
            self.move_to(&better);
        }
        // A standalone host, or a daemon from before updates, says nothing of them.
        let Some(u) = update else {
            self.updates.set_visible(false);
            return;
        };
        self.setting.set(true);
        self.updates.set_visible(true);
        match u.newer.as_deref() {
            Some(newer) => {
                let (words, button) = match u.state.as_str() {
                    "downloading" => (format!("Downloading {newer}…"), None),
                    "installing" => (format!("Installing {newer}: the host restarts, and this app closes and comes back in a minute or two."), None),
                    _ if !u.can_install => (format!("This computer has {}. {}", u.version, sentence(&u.why_not)), None),
                    "failed" => (format!("This computer has {}. {}", u.version, sentence(&u.words)), Some("Try Again")),
                    _ => (format!("This computer has {}, and installing gets {newer} from remoteman.ruxn.com. It takes a minute or two, while no device can connect.", u.version), Some("Install")),
                };
                self.notice.set_title(&format!("remoteman host {newer} is available"));
                self.notice.set_subtitle(&words);
                self.install_update.set_visible(button.is_some());
                self.install_update.set_label(button.unwrap_or("Install"));
                self.notice.set_visible(true);
            }
            None => self.notice.set_visible(false),
        }
        let mut words = sentence(&u.words);
        if u.mode == "off" {
            words.push_str(" The host doesn't look for updates by itself.");
        }
        self.version.set_title(&format!("Version {}", u.version));
        self.version.set_subtitle(&words);
        self.check.set_sensitive(!u.busy());
        self.auto_update.set_active(u.mode == "install");
        self.auto_update.set_sensitive(!u.said && u.can_install);
        self.auto_update.set_subtitle(&if u.said {
            format!("Set by the host's command line (--updates {}).", u.mode)
        } else if !u.can_install {
            sentence(&u.why_not)
        } else {
            "When there is a new version and no device is connected. The host restarts for a minute or two while it installs, and this app with it.".to_owned()
        });
        self.setting.set(false);
        // A newer host, once a run of this program (it installs itself where the owner said so,
        // and says so when it has); and the update, once it has installed.
        let news = match (u.state.as_str(), &u.newer) {
            ("available", Some(newer)) if u.mode != "install" && u.can_install => Some((newer.clone(), format!("remoteman host {newer} is available"), "Install it in Remoteman Host, on its Sharing page.".to_owned())),
            ("updated", _) => Some((u.version.clone(), format!("remoteman host is updated to {}", u.version), format!("It was {}.", u.words.trim_start_matches("updated from ").split(" to ").next().unwrap_or_default()))),
            _ => None,
        };
        if let Some((version, title, text)) = news
            && self.told_update.borrow().as_deref() != Some(version.as_str())
        {
            let note = gtk::gio::Notification::new(&title);
            note.set_body(Some(&text));
            self.app.send_notification(Some("update"), &note);
            say(format_args!("notified: {title}: {text}"));
            *self.told_update.borrow_mut() = Some(version);
        }
    }

    /// Install the newer host: at once, or, with a device connected, once its owner has said
    /// it may be let go.
    fn install_update(self: &Rc<Self>) {
        let newer = self.shown_update.borrow().as_ref().and_then(|u| u.newer.clone()).unwrap_or_default();
        let device = match self.shown.borrow().as_ref() {
            Some(State::Sharing { client: Some(c), .. }) => Some(c.name.clone()),
            Some(State::Sharing { devices, .. }) => devices.iter().find(|d| d.connected).map(|d| d.name.clone()),
            _ => None,
        };
        let Some(device) = device else { return self.tell("update install") };
        let alert = adw::AlertDialog::new(
            Some(&format!("Install remoteman host {newer} now?")),
            Some(&format!("{device} is connected. Installing disconnects it, and no device can connect for a minute or two while the host restarts.")),
        );
        alert.add_responses(&[("cancel", "Not Now"), ("install", "Disconnect and Install")]);
        alert.set_response_appearance("install", adw::ResponseAppearance::Suggested);
        let ui = self.clone();
        alert.connect_response(Some("install"), move |_, _| ui.tell("update install anyway"));
        alert.present(Some(&self.window));
    }

    /// Give way to `appimage`'s Remoteman Host: start it, and leave once it has started. The
    /// host itself runs on.
    fn move_to(self: &Rc<Self>, appimage: &std::path::Path) {
        if self.moving.get() || std::env::var_os("REMOTEMAN_NO_SWITCH").is_some() {
            return;
        }
        let mut command = command_for(appimage);
        command.env("REMOTEMAN_TRAY_AFTER", std::process::id().to_string());
        if !self.window.is_visible() {
            command.arg("--background");
        }
        match command.spawn() {
            Ok(_) => {
                say(format_args!("moved to {}", appimage.display()));
                self.moving.set(true);
                if let Some(icon) = self.icon.borrow_mut().take() {
                    icon.shutdown().wait();
                }
                self.app.quit();
            }
            Err(e) => say_err(format_args!("remoteman-tray: couldn't start {} ({e}); this one goes on", appimage.display())),
        }
    }

    fn device_row(self: &Rc<Self>, device: &Device) -> adw::ActionRow {
        let row = adw::ActionRow::builder().title(&device.name).subtitle(if device.connected { "Connected now" } else { "Paired" }).use_markup(false).build();
        if device.connected {
            let disconnect = gtk::Button::builder().label("Disconnect").valign(gtk::Align::Center).build();
            let ui = self.clone();
            disconnect.connect_clicked(move |_| ui.tell("drop"));
            row.add_suffix(&disconnect);
        }
        let revoke = gtk::Button::builder().label("Revoke…").valign(gtk::Align::Center).css_classes(["destructive-action"]).build();
        let (ui, device) = (self.clone(), device.clone());
        revoke.connect_clicked(move |_| {
            let alert = adw::AlertDialog::new(Some(&format!("Revoke {}?", device.name)), Some("It is disconnected if it is connected now, and has to be paired again before it can connect."));
            alert.add_responses(&[("cancel", "Cancel"), ("revoke", "Revoke")]);
            alert.set_response_appearance("revoke", adw::ResponseAppearance::Destructive);
            let (ui2, fingerprint) = (ui.clone(), device.fingerprint.clone());
            alert.connect_response(Some("revoke"), move |_, _| ui2.tell(&format!("revoke {fingerprint}")));
            alert.present(Some(&ui.window));
        });
        row.add_suffix(&revoke);
        row
    }

    /// Start or stop the host service, and wait a moment for it to say so.
    fn share(self: &Rc<Self>, on: bool) {
        if on { host::start() } else { host::stop() }
        let ui = self.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || ui.refresh());
    }

    fn run(self: &Rc<Self>, cmd: Cmd) {
        match cmd {
            Cmd::Open => self.open("sharing"),
            Cmd::Pair => {
                self.tell("pair on");
                self.open("devices");
            }
            Cmd::Send => {
                let ui = self.clone();
                gtk::FileDialog::builder().title("Send a File to the Device").build().open(None::<&gtk::Window>, gtk::gio::Cancellable::NONE, move |chosen| {
                    if let Some(path) = chosen.ok().and_then(|f| f.path()) {
                        match host::ask(&format!("send {}", path.display())).as_deref() {
                            Some("ok") => ui.toast("Sending the file"),
                            Some(other) => ui.toast(other),
                            None => ui.toast("The host isn't running"),
                        }
                    }
                });
            }
            Cmd::Disconnect => self.tell("drop"),
            Cmd::Pause => self.share(false),
            Cmd::Resume => self.share(true),
            Cmd::Quit => {
                host::stop();
                if let Some(icon) = self.icon.borrow_mut().take() {
                    icon.shutdown().wait();
                }
                self.app.quit();
            }
        }
    }
}

fn build(app: &adw::Application) -> Rc<Ui> {
    let name = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_owned()).unwrap_or_else(|_| "this computer".into());

    // Sharing.
    let share = adw::SwitchRow::builder().title("Share This Computer").build();
    let status = adw::ActionRow::builder().title("").subtitle_lines(4).use_markup(false).build();
    let disconnect = gtk::Button::builder().label("Disconnect").valign(gtk::Align::Center).visible(false).build();
    status.add_suffix(&disconnect);
    let sharing_group = adw::PreferencesGroup::builder().title("Sharing").build();
    sharing_group.add(&share);
    sharing_group.add(&status);
    let later = adw::PreferencesGroup::new();
    let at_sign_in = adw::SwitchRow::builder().title("Open remoteman when I sign in").subtitle("The icon in the top bar. Sharing itself starts at sign-in once it has been turned on").active(autostart().exists()).build();
    let notify = adw::SwitchRow::builder().title("Notify me when a device connects").active(notifies()).build();
    later.add(&at_sign_in);
    later.add(&notify);
    // Run from an AppImage on a computer whose host is not the daemon yet: the way to make it
    // that. (The window is known only further down, so the button is wired there.)
    // Or, where it is that already but older than this AppImage: the way to bring it up to
    // this one.
    let outdated = appimage().is_some() && installed_older();
    let whole = match outdated {
        true => adw::PreferencesGroup::builder()
            .title("The whole-computer host is out of date")
            .description(format!(
                "It was installed from an older version of this app{}, and keeps running that version until it is installed again from this one ({}). Your paired devices and settings stay as they are.",
                installed_version().map(|v| format!(" ({v})")).unwrap_or_default(),
                env!("CARGO_PKG_VERSION")
            ))
            .build(),
        false => adw::PreferencesGroup::builder().title("Before anyone has signed in").description("As it is, devices reach this computer only while you are signed in and it is unlocked or may be unlocked for them. Installed for the whole computer, sharing starts when the computer does: a device is shown the login screen when nobody is signed in.").build(),
    };
    let install = adw::ButtonRow::builder().title(if outdated { "Update the Whole-Computer Host…" } else { "Install for the Whole Computer…" }).build();
    whole.add(&install);
    // Not installed, and it couldn't be here: said instead of offered.
    if let (false, Some(manager)) = (outdated, unsupported_login_manager()) {
        whole.set_description(Some(&format!("Devices reach this computer while you are signed in and it is unlocked or may be unlocked for them. Sharing before anyone has signed in needs GDM or Plasma Login as the login screen, and {manager}")));
        install.set_visible(false);
    }
    whole.set_visible(appimage().is_some() && (!installed() || outdated));
    let graphics = adw::ComboRow::builder().title("Graphics card").subtitle(GRAPHICS_SAID).model(&gtk::StringList::new(&GRAPHICS.map(|g| g.1))).visible(false).build();
    let sharing_page = adw::PreferencesPage::new();
    sharing_page.add(&sharing_group);
    sharing_page.add(&later);
    sharing_page.add(&whole);
    let picture = adw::PreferencesGroup::builder().title("Picture").build();
    picture.add(&graphics);
    sharing_page.add(&picture);
    // The whole-computer host's updates (shown once its daemon says how they stand).
    let updates = adw::PreferencesGroup::builder().title("Updates").visible(false).build();
    let install_update = gtk::Button::builder().label("Install").valign(gtk::Align::Center).css_classes(["suggested-action"]).build();
    let notice = adw::ActionRow::builder().title("").subtitle_lines(4).use_markup(false).visible(false).build();
    notice.add_suffix(&install_update);
    let check = gtk::Button::builder().label("Check Now").valign(gtk::Align::Center).build();
    let version = adw::ActionRow::builder().title("").subtitle_lines(4).use_markup(false).build();
    version.add_suffix(&check);
    let auto_update = adw::SwitchRow::builder().title("Install updates by themselves").build();
    updates.add(&notice);
    updates.add(&version);
    updates.add(&auto_update);
    sharing_page.add(&updates);

    // Devices.
    let pair = adw::ButtonRow::builder().title("Pair a Device…").build();
    let pair_group = adw::PreferencesGroup::new();
    pair_group.add(&pair);
    let devices = adw::PreferencesGroup::builder().title("Paired devices").description("A revoked device has to be paired again before it can connect.").build();
    let clipboard = adw::SwitchRow::builder().title("Share the clipboard with devices").subtitle("Text and pictures copied on either side can be pasted on the other").build();
    let files = adw::SwitchRow::builder().title("Receive files from devices").subtitle("Into Downloads, never over an existing file").build();
    let sharing_what = adw::PreferencesGroup::builder().title("Clipboard and files").build();
    sharing_what.add(&clipboard);
    sharing_what.add(&files);
    let unlock = adw::ComboRow::builder()
        .title("A paired device")
        .subtitle("Unlocked for a device, this computer's own screens stay off unless the device mirrors them, and it locks again when the device leaves")
        .model(&gtk::StringList::new(&UNLOCKS.map(|u| u.1)))
        .build();
    let locked = adw::PreferencesGroup::builder().title("When this computer is locked").build();
    locked.add(&unlock);
    let address = adw::ActionRow::builder().title("Address").subtitle("").subtitle_selectable(true).css_classes(["property"]).build();
    let key = adw::ActionRow::builder().title("Key fingerprint").subtitle("").subtitle_selectable(true).css_classes(["property"]).build();
    let reach = adw::PreferencesGroup::builder().title("Address and key").description("What to enter on a device to reach this computer. A device shows the same fingerprint once it is paired.").build();
    reach.add(&address);
    reach.add(&key);
    let devices_page = adw::PreferencesPage::new();
    devices_page.add(&pair_group);
    devices_page.add(&devices);
    devices_page.add(&sharing_what);
    devices_page.add(&locked);
    devices_page.add(&reach);

    // About.
    let about = adw::StatusPage::builder().icon_name("dev.remoteman.Host").title("remoteman host").description(format!("Version {}\nShares this computer's screen with your paired devices.", env!("CARGO_PKG_VERSION"))).build();

    let stack = adw::ViewStack::new();
    stack.add_titled_with_icon(&sharing_page, Some("sharing"), "Sharing", "network-transmit-receive-symbolic");
    stack.add_titled_with_icon(&devices_page, Some("devices"), "Devices", "computer-symbolic");
    stack.add_titled_with_icon(&about, Some("about"), "About", "help-about-symbolic");
    let header = adw::HeaderBar::builder().title_widget(&adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Wide).build()).build();
    let pairing = adw::Banner::builder().title("Pairing is open: the next new device to connect is paired, then pairing closes").button_label("Close Pairing").build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&pairing);
    content.append(&stack);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&content));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&toasts));
    // Closing the window leaves the icon and the sharing as they are.
    let window = adw::ApplicationWindow::builder().application(app).title("remoteman host").default_width(640).default_height(720).hide_on_close(true).content(&toolbar).build();

    install.connect_activated({
        let (window, whole) = (window.clone(), whole.clone());
        move |_| {
            let alert = match outdated {
                true => adw::AlertDialog::new(Some("Update the whole-computer host?"), Some("The host in /usr/local/lib/remoteman is replaced with this version and restarted. A device connected now is disconnected for a moment. You are asked for an administrator's password.")),
                false => adw::AlertDialog::new(Some("Install for the whole computer?"), Some("The host is copied to /usr/local/lib/remoteman and starts with the computer from now on, as a system service. Your paired devices stay paired. You are asked for an administrator's password.\n\nTo undo it: run this AppImage in a terminal with sudo and the word remove.")),
            };
            alert.add_responses(&[("cancel", "Cancel"), ("install", if outdated { "Update" } else { "Install" })]);
            alert.set_response_appearance("install", adw::ResponseAppearance::Suggested);
            let (window2, whole) = (window.clone(), whole.clone());
            alert.connect_response(Some("install"), move |_, _| {
                let window = window2.clone();
                let Some(appimage) = appimage() else { return };
                let whole = whole.clone();
                glib::spawn_future_local(async move {
                    // pkexec asks for the password itself, and hands the AppImage's own
                    // install step (scripts/install-daemon.sh) to root.
                    let said = match gtk::gio::Subprocess::newv(&[std::ffi::OsStr::new("pkexec"), appimage.as_os_str(), std::ffi::OsStr::new("install")], gtk::gio::SubprocessFlags::STDOUT_PIPE | gtk::gio::SubprocessFlags::STDERR_MERGE) {
                        Ok(run) => match run.communicate_utf8_future(None).await {
                            Ok((out, _)) if run.is_successful() => {
                                whole.set_visible(false);
                                Ok(out.map(|o| o.to_string()).unwrap_or_default())
                            }
                            Ok((out, _)) => Err(out.map(|o| o.to_string()).unwrap_or_default()),
                            Err(e) => Err(e.to_string()),
                        },
                        Err(e) => Err(e.to_string()),
                    };
                    let last = |text: &str| text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned();
                    let (title, body) = match &said {
                        Ok(out) => (if outdated { "The whole-computer host is up to date" } else { "Installed for the whole computer" }, last(out)),
                        // All of it: the reason comes first, and what to do instead after it.
                        Err(why) => (if outdated { "It was not updated" } else { "It was not installed" }, why.trim().to_owned()),
                    };
                    let done = adw::AlertDialog::new(Some(title), Some(&body));
                    done.add_responses(&[("ok", "OK")]);
                    done.present(Some(&window));
                });
            });
            alert.present(Some(&window));
        }
    });

    let ui = Rc::new(Ui {
        app: app.clone(),
        window,
        stack,
        toasts,
        name,
        share,
        status,
        disconnect,
        pairing,
        pair,
        devices,
        rows: RefCell::new(Vec::new()),
        clipboard,
        files,
        unlock,
        graphics,
        address,
        key,
        setting: Cell::new(false),
        shown: RefCell::new(None),
        icon: RefCell::new(None),
        asking: RefCell::new(None),
        updates,
        notice,
        install_update,
        version,
        check,
        auto_update,
        shown_update: RefCell::new(None),
        told_update: RefCell::new(None),
        moving: Cell::new(false),
    });

    at_sign_in.connect_active_notify({
        let ui = ui.clone();
        move |row| {
            if let Err(e) = set_autostart(row.is_active()) {
                ui.toast(&format!("That couldn't be changed: {e}"));
            }
        }
    });
    notify.connect_active_notify({
        let ui = ui.clone();
        move |row| {
            if let Err(e) = set_notifies(row.is_active()) {
                ui.toast(&format!("That couldn't be changed: {e}"));
            }
        }
    });

    ui.share.connect_active_notify({
        let ui = ui.clone();
        move |row| {
            if !ui.setting.get() {
                ui.share(row.is_active());
            }
        }
    });
    ui.disconnect.connect_clicked({
        let ui = ui.clone();
        move |_| ui.tell("drop")
    });
    ui.install_update.connect_clicked({
        let ui = ui.clone();
        move |_| ui.install_update()
    });
    ui.check.connect_clicked({
        let ui = ui.clone();
        move |_| ui.tell("update check")
    });
    ui.auto_update.connect_active_notify({
        let ui = ui.clone();
        move |row| {
            if !ui.setting.get() {
                ui.tell(&format!("set updates {}", if row.is_active() { "install" } else { "check" }));
            }
        }
    });
    ui.pair.connect_activated({
        let ui = ui.clone();
        move |_| ui.tell("pair on")
    });
    ui.pairing.connect_button_clicked({
        let ui = ui.clone();
        move |_| ui.tell("pair off")
    });
    ui.unlock.connect_selected_notify({
        let ui = ui.clone();
        move |row| {
            if !ui.setting.get() {
                ui.tell(&format!("allow unlock {}", UNLOCKS[(row.selected() as usize).min(UNLOCKS.len() - 1)].0));
            }
        }
    });
    ui.graphics.connect_selected_notify({
        let ui = ui.clone();
        move |row| {
            if !ui.setting.get() {
                ui.tell(&format!("allow graphics {}", GRAPHICS[(row.selected() as usize).min(GRAPHICS.len() - 1)].0));
            }
        }
    });
    for (row, what) in [(&ui.clipboard, "clipboard"), (&ui.files, "files")] {
        let ui = ui.clone();
        row.connect_active_notify(move |row| {
            if !ui.setting.get() {
                ui.tell(&format!("allow {what} {}", if row.is_active() { "on" } else { "off" }));
            }
        });
    }
    ui
}

/// Save a picture of the window as it is drawn.
fn shoot(window: &adw::ApplicationWindow, path: &str) {
    let (w, h) = (window.width() as f32, window.height() as f32);
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, w as f64, h as f64);
    let saved = snapshot.to_node().zip(window.native().and_then(|n| n.renderer())).map(|(node, renderer)| renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, w, h))).save_to_png(path));
    match saved {
        Some(Ok(())) => say(format_args!("saved {path}")),
        _ => say(format_args!("couldn't save {path}")),
    }
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let background = args.iter().any(|a| a == "--background");
    let (page, shot, after) = (value("--page"), value("--shot"), value("--after").and_then(|s| s.parse::<f64>().ok()).unwrap_or(1.5));
    wait_for_the_one_before();
    // Opened from another AppImage than the whole-computer install's, which isn't older: that
    // one runs instead (its updates keep it up to date).
    if std::env::var_os("REMOTEMAN_NO_SWITCH").is_none()
        && shot.is_none()
        && let Some(better) = better_appimage()
    {
        use std::os::unix::process::CommandExt;
        let e = command_for(&better).args(&args).exec();
        say_err(format_args!("remoteman-tray: couldn't run {} ({e}); this one goes on", better.display()));
    }
    // An entry that opens this program at sign-in names the AppImage to start from now on.
    if autostart().exists()
        && let Err(e) = set_autostart(true)
    {
        say_err(format_args!("remoteman-tray: the entry that opens it at sign-in couldn't be written ({e})"));
    }

    // One of it: opening it again brings the window of the one that runs.
    let app = adw::Application::builder().application_id("dev.remoteman.Host").build();
    let ui: Rc<RefCell<Option<Rc<Ui>>>> = Rc::default();
    app.connect_startup(|_| gtk::Window::set_default_icon_name("dev.remoteman.Host"));
    app.connect_activate(move |app| {
        if let Some(ui) = ui.borrow().as_ref() {
            return ui.open(page.as_deref().unwrap_or("sharing"));
        }
        let built = build(app);
        // The icon lives on while the window is closed.
        std::mem::forget(app.hold());
        let (tx, rx) = mpsc::channel::<Cmd>();
        // Started at sign-in, the top bar's place for icons may not be up yet: wait for it
        // then, where a start by hand says at once that there is none.
        match (Icon { state: State::Paused, name: built.name.clone(), tx }).assume_sni_available(background).spawn() {
            Ok(handle) => *built.icon.borrow_mut() = Some(handle),
            // No place for icons on this desktop: the window is all there is.
            Err(e) => say_err(format_args!("remoteman-tray: no icon in the top bar ({e}); use the window")),
        }
        built.refresh();
        // Said once at start, since the icon may be all that is shown.
        if appimage().is_some() && installed_older() {
            let note = gtk::gio::Notification::new("Update the whole-computer host");
            note.set_body(Some("It is older than this app. Open Remoteman Host to update it."));
            app.send_notification(Some("outdated"), &note);
        }
        glib::timeout_add_local(std::time::Duration::from_millis(150), {
            let ui = built.clone();
            move || {
                while let Ok(cmd) = rx.try_recv() {
                    ui.run(cmd);
                }
                glib::ControlFlow::Continue
            }
        });
        glib::timeout_add_seconds_local(1, {
            let ui = built.clone();
            move || {
                ui.refresh();
                glib::ControlFlow::Continue
            }
        });
        if !background || built.icon.borrow().is_none() || shot.is_some() {
            built.open(page.as_deref().unwrap_or("sharing"));
        }
        if let Some(path) = shot.clone() {
            let ui = built.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis((after * 1000.0) as u64), move || {
                shoot(&ui.window, &path);
                if let Some(icon) = ui.icon.borrow_mut().take() {
                    icon.shutdown().wait();
                }
                ui.app.quit();
            });
        }
        *ui.borrow_mut() = Some(built);
    });
    app.run_with_args::<&str>(&[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;

    #[test]
    fn the_icon_has_a_shape_for_each_state() {
        let (tx, _rx) = mpsc::channel();
        let mut icon = Icon { state: State::Paused, name: "desk".into(), tx };
        let sharing = |client| State::Sharing { fingerprint: String::new(), port: 7791, pairing: false, clipboard: false, files: false, unlock: String::new(), client, devices: Vec::new(), sent: host::Sent::default(), pending: None, graphics: host::Graphics::default() };
        let device = host::Client { name: "pad".into(), since: 0, width: 1, height: 1, refresh: 60, placement: String::new(), picture: String::new(), sound: false };
        let mut names = Vec::new();
        for state in [State::Paused, State::Failed("why".into()), sharing(None), sharing(Some(device))] {
            icon.state = state;
            names.push(icon.icon_name());
        }
        assert_eq!(names, ["dev.remoteman.Host-paused-symbolic", "dev.remoteman.Host-failed-symbolic", "dev.remoteman.Host-symbolic", "dev.remoteman.Host-connected-symbolic"]);
        // Each has its picture, where the installer takes it from.
        for name in names {
            let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/linux").join(format!("{name}.svg"));
            assert!(file.exists(), "{} is missing", file.display());
        }
    }

    #[test]
    fn only_an_older_host_is_offered_as_an_update() {
        assert!(version_before("0.1.6", "0.1.15"));
        assert!(version_before("0.1.15", "0.2"));
        assert!(version_before("0.9.99", "1.0.0"));
        // The same version, or a newer one: installing from this AppImage would go back.
        assert!(!version_before("0.1.15", "0.1.15"));
        assert!(!version_before("0.2", "0.2.0"));
        assert!(!version_before("0.1.15", "0.1.6"));
        assert!(!version_before("0.2.0", "0.1.99"));
        // What isn't a version is older than one, and nothing is older than it.
        assert!(version_before("", "0.1.15"));
        assert!(version_before("0.1.x", "0.1.15"));
        assert!(!version_before("0.1.15", "garbage"));
    }

    #[test]
    fn the_two_choices_are_kept_and_taken_back() {
        let dir = std::env::temp_dir().join(format!("remoteman-tray-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // SAFETY: the only test that reads or sets these.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
            std::env::set_var("XDG_STATE_HOME", dir.join("state"));
        }
        assert!(!autostart().exists() && !notifies());
        set_autostart(true).unwrap();
        let entry = std::fs::read_to_string(autostart()).unwrap();
        assert!(autostart().starts_with(dir.join("config/autostart")));
        assert!(entry.contains("--background") && entry.contains("Type=Application"), "{entry}");
        set_autostart(false).unwrap();
        set_autostart(false).unwrap();
        assert!(!autostart().exists());
        set_notifies(true).unwrap();
        assert!(notifies());
        set_notifies(false).unwrap();
        set_notifies(false).unwrap();
        assert!(!notifies());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
