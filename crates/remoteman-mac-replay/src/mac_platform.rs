// The shared launcher owns navigation, fields and dialogs. AppKit owns the
// session's video/input view and the secure host-password prompt.
use crate::settings;
use clap::Parser;
use gpui::{
    AnyElement, App, Bounds, Context, DisplayId, Entity, Image, ImageFormat, KeyBinding, Menu,
    MenuItem, Pixels, Window, actions, div, prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remoteman_ui::{ThemeFlavor, text_input};
use remoteman_viewer_app::{J, Notify, Platform, Viewer, cmd, label, localized_format};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "nearby.rs"]
mod nearby;
#[path = "mac_preferences.rs"]
pub(super) mod preferences;

#[derive(Parser)]
#[command(about = "Remoteman Viewer für macOS")]
struct Options {
    /// Direkt mit einem eindeutig benannten gespeicherten Rechner verbinden.
    computer: Option<String>,
    /// Separate Rechnerliste, Einstellungen und Clientidentität.
    #[arg(long)]
    state: Option<PathBuf>,
}

#[link(name = "RemotemanLive")]
unsafe extern "C" {
    fn rm_release_check();
    fn rm_attach_nearby_window(owner: *mut c_void, child: *mut c_void);
    fn rm_library_init(state: *const c_char);
    fn rm_machines_read() -> *mut c_char;
    fn rm_machines_revision() -> u64;
    fn rm_machines_command(command: *const c_char) -> *mut c_char;
    fn rm_viewer_uses_german() -> bool;
    fn rm_settings_revision() -> u64;
    fn rm_settings_read() -> *mut c_char;
    fn rm_live_start(view: *mut c_void, id: *const c_char, mirror_address: *const c_char) -> *mut c_char;
    fn rm_live_can_retry_mirror(view: *mut c_void) -> bool;
    fn rm_live_status(view: *mut c_void) -> *mut c_char;
    fn rm_live_second_factor(view: *mut c_void, code: *const c_char, remember: bool);
    fn rm_live_unlock_prompt(view: *mut c_void);
    fn rm_launcher_window(view: *mut c_void);
    fn rm_session_window(view: *mut c_void, name: *const c_char);
    fn rm_enter_session_fullscreen(view: *mut c_void);
    fn rm_show_session(view: *mut c_void);
    fn rm_remove_session_window(view: *mut c_void);
    fn rm_open_settings_window();
    fn rm_back_from_settings();
    pub(super) fn rm_show_launcher();
    fn rm_hide_launcher();
    fn rm_live_end(view: *mut c_void);
    fn rm_live_end_all();
    fn free(p: *mut c_void);
}

pub(super) fn take(raw: *mut c_char) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    let value = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { free(raw.cast()) };
    Some(value)
}

fn read(raw: *mut c_char) -> Result<Value, String> {
    take(raw)
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(|| label("Could not read the viewer data.", "Die Daten des Viewers konnten nicht gelesen werden.").to_owned())
}

fn machines_command(command: &Value) -> Result<(), String> {
    let wire = CString::new(command.to_string()).expect("escaped JSON");
    match take(unsafe { rm_machines_command(wire.as_ptr()) }) {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

actions!(remoteman_viewer, [Quit, CheckUpdates]);

struct PendingWake {
    id: String,
    address: String,
    ready_at: Instant,
}

struct Thumbnail {
    source: Value,
    image: Arc<Image>,
}

#[derive(Default)]
struct Thumbnails {
    current: HashMap<String, Thumbnail>,
    retired: Vec<Arc<Image>>,
}

impl Thumbnails {
    fn update(&mut self, machines: &Value) {
        let mut previous = std::mem::take(&mut self.current);
        for computer in machines.a("computers") {
            let source = computer.o("thumbnail");
            let path = source.s("path");
            if path.is_empty() {
                continue;
            }
            let id = computer.s("id");
            let prior = previous.remove(id);
            if let Some(prior) = prior {
                if &prior.source == source {
                    self.current.insert(id.to_owned(), prior);
                    continue;
                }
                self.retired.push(prior.image);
            }
            if let Ok(bytes) = std::fs::read(path) {
                // GPUI keys decoded images by content, so replacing a JPEG at the same path
                // gives the card a new asset as soon as the library notices the write.
                let image = Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes));
                self.current.insert(
                    id.to_owned(),
                    Thumbnail {
                        source: source.clone(),
                        image,
                    },
                );
            }
        }
        self.retired
            .extend(previous.into_values().map(|thumbnail| thumbnail.image));
    }

    fn evict(&mut self, cx: &mut App) {
        for image in self.retired.drain(..) {
            if !self
                .current
                .values()
                .any(|thumbnail| thumbnail.image.id() == image.id())
            {
                image.remove_asset(cx);
            }
        }
    }
}

#[derive(PartialEq)]
enum SessionStart {
    Launcher,
    CommandLine,
    MirrorRetry,
    Wake,
}

struct SessionRequest {
    computer: Value,
    start: SessionStart,
}

#[derive(Default)]
struct SessionWindows {
    // Reserve the computer ID before opening its GPUI window. A null handle
    // represents a queued request that has not attached its AppKit view yet.
    views: HashMap<String, *mut c_void>,
    pending: VecDeque<SessionRequest>,
    notices: VecDeque<String>,
}

struct Launcher(gpui::WindowHandle<Viewer>);

/// Where the discovery window's opening leaves its outcome.
type NearbyOpening = Rc<RefCell<Option<Result<gpui::WindowHandle<nearby::NearbyWindow>, String>>>>;
impl gpui::Global for Launcher {}

pub(super) fn launcher(cx: &App) -> Option<gpui::WindowHandle<Viewer>> {
    cx.try_global::<Launcher>().map(|launcher| launcher.0)
}

enum SettingsPage {
    Closed,
    Open(settings::Destination),
    Notice(&'static str, &'static str),
    Visible,
}

struct Mac {
    options: Options,
    sessions: Rc<RefCell<SessionWindows>>,
    window_computer: Option<String>,
    request: Option<SessionRequest>,
    view: *mut c_void,
    machines: Value,
    thumbnails: Thumbnails,
    prefs: Value,
    screen: Value,
    dialog: Value,
    active: Option<Value>,
    confirm_first_pairing: bool,
    start_fullscreen_pending: bool,
    waking: Option<PendingWake>,
    toast: Option<String>,
    revision: (u64, u64),
    open_nearby_requested: bool,
    nearby_window: Option<gpui::WindowHandle<nearby::NearbyWindow>>,
    /// The discovery window while it opens (GPUI opens windows as a task): its outcome, for the
    /// next tick to take.
    nearby_opening: Option<NearbyOpening>,
    settings_page: SettingsPage,
    settings_view: Option<Entity<settings::Settings>>,
    effects: Vec<Value>,
}

impl Mac {
    fn new(options: Options) -> Self {
        Self {
            options,
            sessions: Default::default(),
            window_computer: None,
            request: None,
            view: ptr::null_mut(),
            machines: json!({}),
            thumbnails: Thumbnails::default(),
            prefs: Value::Null,
            screen: json!({"kind":"computers"}),
            dialog: Value::Null,
            active: None,
            confirm_first_pairing: false,
            start_fullscreen_pending: false,
            waking: None,
            toast: None,
            revision: (0, 0),
            open_nearby_requested: false,
            nearby_window: None,
            nearby_opening: None,
            settings_page: SettingsPage::Closed,
            settings_view: None,
            effects: vec![],
        }
    }

    fn load(&mut self) -> Result<(), String> {
        let revision = unsafe { (rm_machines_revision(), rm_settings_revision()) };
        let machines = read(unsafe { rm_machines_read() })?;
        self.prefs = read(unsafe { rm_settings_read() })?;
        if self.window_computer.is_none() { self.thumbnails.update(&machines); }
        self.machines = machines;
        self.revision = revision;
        Ok(())
    }

    fn computer(&self, address: &str) -> Option<Value> {
        self.machines
            .a("computers")
            .iter()
            .find(|c| c.s("address") == address)
            .cloned()
    }

    fn logout(&mut self) {
        self.waking = None;
        self.confirm_first_pairing = false;
        self.start_fullscreen_pending = false;
        if self.active.take().is_some() {
            unsafe { rm_live_end(self.view) }
        }
        self.screen = json!({"kind":"computers"});
        self.dialog = Value::Null;
        self.effects
            .push(cmd("title", json!({"text":"Remoteman Viewer"})));
    }

    fn request_session(&mut self, computer: Value, start: SessionStart) -> Result<(), String> {
        let id = computer.s("id");
        if self.window_computer.as_deref() == Some(id) {
            return if start == SessionStart::Wake {
                self.wait_for_wake(&computer, Instant::now());
                Ok(())
            } else {
                self.start_session(computer, start)
            };
        }
        let mut sessions = self.sessions.borrow_mut();
        if let Some(&view) = sessions.views.get(id) {
            if view.is_null() {
                // Open the most recently selected pending window last so it receives focus.
                if let Some(index) = sessions.pending.iter().position(|r| r.computer.s("id") == id)
                    && let Some(request) = sessions.pending.remove(index)
                {
                    sessions.pending.push_back(request);
                }
            } else {
                drop(sessions);
                unsafe { rm_show_session(view) };
            }
            return Ok(());
        }
        sessions.views.insert(id.to_owned(), ptr::null_mut());
        sessions.pending.push_back(SessionRequest { computer, start });
        Ok(())
    }

    fn set_session_name(&mut self, computer: &Value) {
        let name = computer.s("name");
        self.effects.push(cmd("title", json!({"text":format!("{name} · Remoteman Viewer")})));
        if !self.view.is_null() {
            let name = CString::new(name.replace('\0', "�")).expect("sanitized menu title");
            unsafe { rm_session_window(self.view, name.as_ptr()) };
        }
    }

    fn start_session(&mut self, computer: Value, start: SessionStart) -> Result<(), String> {
        self.logout();
        let id = CString::new(computer.s("id")).map_err(|_| label("Invalid computer ID.", "Ungültige Computerkennung."))?;
        self.show_connecting(&computer, "");
        let mirror_address = (start == SessionStart::MirrorRetry)
            .then(|| CString::new(computer.s("address")))
            .transpose()
            .map_err(|_| label("Invalid computer address.", "Ungültige Computeradresse."))?;
        let error = unsafe {
            rm_live_start(self.view, id.as_ptr(), mirror_address.as_ref().map_or(ptr::null(), |s| s.as_ptr()))
        };
        if let Some(message) = take(error) {
            self.screen["kind"] = "problem".into();
            self.screen["problem"] = json!({"kind":"ended","said":message});
        } else {
            self.confirm_first_pairing =
                start != SessionStart::CommandLine && computer.b("pairing") && computer.s("paired").is_empty();
            self.active = Some(computer);
        }
        Ok(())
    }

    fn show_connecting(&mut self, computer: &Value, message: &str) {
        self.toast = None;
        let name = computer.s("name");
        self.set_session_name(computer);
        self.screen = json!({"kind":"connecting","address":computer["address"],"name":name,"message":message});
    }

    fn wait_for_wake(&mut self, computer: &Value, now: Instant) {
        self.logout();
        self.show_connecting(
            computer,
            label("Wake signal sent. Connecting in 10 seconds.", "Wecksignal gesendet. Der Verbindungsversuch startet in 10 Sekunden."),
        );
        self.waking = Some(PendingWake {
            id: computer.s("id").to_owned(),
            address: computer.s("address").to_owned(),
            ready_at: now + Duration::from_secs(10),
        });
    }

    fn connect_after_wake(&mut self, target: PendingWake) -> Result<(), String> {
        self.load()?;
        let computer = self
            .machines
            .a("computers")
            .iter()
            .find(|c| c.s("id") == target.id && c.s("address") == target.address)
            .cloned()
            .ok_or(label("The computer was removed or its address changed while waking it.", "Der Computer wurde während des Aufweckens entfernt oder seine Adresse wurde geändert."))?;
        self.start_session(computer, SessionStart::Launcher)
    }

    fn poll_wake(&mut self, now: Instant) -> bool {
        let Some(target) = self.waking.take_if(|pending| now >= pending.ready_at) else {
            return false;
        };
        if let Err(message) = self.connect_after_wake(target) {
            self.logout();
            self.toast = Some(message);
        }
        true
    }

    fn completed_pairing(&self, status: &Value) -> Option<(Value, String)> {
        let fingerprint = status.s("pairedFingerprint");
        if self.confirm_first_pairing
            && self.screen.s("kind") == "session"
            && status.s("phase") == "streaming"
            && !fingerprint.is_empty()
        {
            Some((self.active.clone()?, fingerprint.to_owned()))
        } else {
            None
        }
    }

    fn announce_pairing(&mut self, session: &Value, fingerprint: &str) {
        if let Some(record) = self.machines.a("computers").iter().find(|saved| {
            saved["id"] == session["id"]
                && saved["address"] == session["address"]
                && !saved.b("pairing")
                && !saved.s("paired").is_empty()
                && saved.s("key") == fingerprint
        }) {
            self.toast = Some(localized_format!(
                "Paired with “{}” · Fingerprint {fingerprint}", "„{}“ gekoppelt · Fingerabdruck {fingerprint}",
                record.s("name")
            ));
        }
    }

    fn return_to_launcher(&mut self, cancelled: bool) -> Result<(), String> {
        let completed =
            if !cancelled && self.confirm_first_pairing && self.screen.s("kind") == "session" {
                read(unsafe { rm_live_status(self.view) })
                    .ok()
                    .and_then(|status| self.completed_pairing(&status))
            } else {
                None
            };
        self.logout();
        self.load()?;
        if let Some((session, fingerprint)) = completed {
            self.announce_pairing(&session, &fingerprint);
        }
        Ok(())
    }

    fn poll_session(&mut self) -> bool {
        let Some(c) = &mut self.active else {
            return false;
        };
        if matches!(self.dialog.s("kind"), "about" | "address" | "forget") {
            return false;
        }
        let Ok(s) = read(unsafe { rm_live_status(self.view) }) else {
            return false;
        };
        if s.b("disconnectRequested") {
            if let Err(message) = self.return_to_launcher(false) {
                self.toast = Some(message);
            }
            return true;
        }
        let mut screen = json!({"name":c["name"],"address":c["address"],"message":s["message"]});
        screen["canRetryMirror"] = s["canRetryMirror"].clone();
        let mut dialog = Value::Null;
        let mut renamed = None;
        if let Some(name) = s["name"]
            .as_str()
            .filter(|name| !name.is_empty() && *name != c.s("name"))
        {
            c["name"] = name.into();
            screen["name"] = name.into();
            renamed = Some(c.clone());
        }
        match s.s("phase") {
            "connecting" => {
                screen["kind"] = "connecting".into();
                if let Some(left) = s["secondFactor"].as_i64() {
                    let problem = if left >= 0 {
                        localized_format!("Invalid code. Attempts remaining: {left}.", "Code ungültig. Verbleibende Versuche: {left}.")
                    } else {
                        String::new()
                    };
                    dialog = json!({"kind":"second-factor","name":c["name"],"problem":problem});
                    if self.dialog.b("invalid") && self.dialog["left"] == left {
                        dialog = self.dialog.clone();
                    }
                    dialog["left"] = left.into();
                } else if let Some(code) = s["pairingCode"].as_str() {
                    dialog = json!({"kind":"code","name":c["name"],"code":code});
                }
            }
            "streaming" => {
                screen["kind"] = "session".into();
                if self.screen.s("kind") != "session"
                    && self.prefs.o("values").s("gpui.startFullscreen") == "true"
                {
                    self.start_fullscreen_pending = true;
                }
            }
            "failed" => {
                screen["kind"] = "problem".into();
                screen["problem"] = json!({"kind":s.s("problem"),"said":s.s("message")});
            }
            _ => return false,
        }
        let reach = if screen.s("kind") == "session" && self.screen.s("kind") != "session" {
            Some("online")
        } else if screen.o("problem").s("kind") == "unreachable"
            && self.screen.o("problem").s("kind") != "unreachable"
        {
            Some("unreachable")
        } else {
            None
        };
        if let Some(reach) = reach {
            if let Err(message) = machines_command(&cmd(
                "reach",
                json!({"id":c["id"], "address":c["address"], "reach":reach}),
            )) {
                self.toast = Some(message);
            }
        }
        if let Some(c) = renamed { self.set_session_name(&c); }
        if self.screen == screen && self.dialog == dialog {
            return false;
        }
        self.screen = screen;
        self.dialog = dialog;
        true
    }

    fn close_settings(&mut self) {
        self.settings_page = SettingsPage::Closed;
    }

    fn session_finished(&self) -> bool {
        self.window_computer.is_some() && self.screen.s("kind") == "computers" && self.dialog.is_null()
    }

    fn show_computers(&mut self) {
        self.close_settings();
        self.screen = json!({"kind":"computers"});
        self.dialog = Value::Null;
        self.effects.push(cmd("focus-launcher", Value::Null));
    }

    fn perform(&mut self, v: &Value) -> Result<(), String> {
        let address = v.s("address");
        let host = || {
            self.computer(address)
                .ok_or_else(|| label("This computer is no longer in the list.", "Dieser Computer ist nicht mehr in der Liste.").to_owned())
        };
        match v.s("do") {
            "dark" => {}
            "check-update" => unsafe { rm_release_check() },
            "computers" => {
                self.show_computers();
            }
            "open-nearby" => self.open_nearby_requested = true,
            "back" | "cancel-connect" | "disconnect" => {
                self.return_to_launcher(v.s("do") == "cancel-connect")?
            }
            // Settings for every computer: the page the Windows and Linux viewers show, in the
            // launcher beside its sidebar. The Mac's own page keeps the settings that page has no
            // row for ("mac-settings"), and a computer's own.
            "settings" if address.is_empty() => {
                self.close_settings();
                self.screen = json!({"kind":"settings"});
                self.dialog = Value::Null;
                unsafe { rm_open_settings_window() };
            }
            "settings" | "mac-settings" => {
                self.settings_page = SettingsPage::Open(if address.is_empty() {
                    settings::Destination::Current
                } else {
                    settings::Destination::Computer(host()?.s("id").to_owned())
                });
                unsafe { rm_open_settings_window() };
            }
            "close-settings" => {
                self.close_settings();
                unsafe { rm_back_from_settings() };
            }
            "computer" => {
                let c = host()?;
                self.load()?;
                self.screen = json!({"kind":"computer","address":c["address"]});
            }
            "about" if !matches!(self.settings_page, SettingsPage::Closed) => {
                self.settings_page = SettingsPage::Notice(
                    label("About Remoteman Viewer", "Über Remoteman Viewer"),
                    concat!("Version ", env!("CARGO_PKG_VERSION")),
                );
            }
            "about" => self.dialog = json!({"kind":"about","version":env!("CARGO_PKG_VERSION")}),
            "pair" => {
                self.logout();
                self.dialog = json!({"kind":"pair","address":address});
            }
            "pair-go" => {
                machines_command(v)?;
                self.load()?;
                let target = self.machines.s("target");
                let c = self
                    .machines
                    .a("computers")
                    .iter()
                    .find(|c| c.s("id") == target)
                    .cloned()
                    .ok_or(label("Could not find the saved computer.", "Der gespeicherte Computer wurde nicht gefunden."))?;
                self.dialog = Value::Null;
                self.request_session(c, SessionStart::Launcher)?;
            }
            "pair-save" => {
                machines_command(v)?;
                self.load()?;
                self.dialog = Value::Null;
            }
            "retry-mirror" => {
                if let Some(active) = self.active.clone()
                    && active.s("address") == address
                    && self.screen.b("canRetryMirror")
                    && unsafe { rm_live_can_retry_mirror(self.view) }
                {
                    self.start_session(active, SessionStart::MirrorRetry)?;
                }
            }
            "connect" => self.request_session(host()?, SessionStart::Launcher)?,
            "wake" | "wake-only" => {
                let c = host()?;
                if v.s("do") == "wake" && self.window_computer.is_none() && self.sessions.borrow().views.contains_key(c.s("id")) {
                    return self.request_session(c, SessionStart::Wake);
                }
                machines_command(&cmd("wake", json!({"id":c["id"],"address":c["address"]})))?;
                if v.s("do") == "wake" {
                    self.request_session(c, SessionStart::Wake)?;
                } else {
                    self.toast = Some(localized_format!("Wake signal sent to {}.", "Wecksignal an {} gesendet.", c.s("name")));
                }
            }
            "edit-address" | "forget" => {
                let c = host()?;
                self.dialog = json!({"kind":if v.s("do") == "forget" {"forget"} else {"address"},
                    "id":c["id"],"name":c["name"],"address":c["address"]});
            }
            "cancel" => {
                if matches!(self.dialog.s("kind"), "second-factor" | "code") {
                    self.logout();
                    self.load()?
                }
                self.dialog = Value::Null;
            }
            "ok" if self.dialog.s("kind") == "forget" => {
                machines_command(&cmd("forget", json!({"id":self.dialog["id"]})))?;
                self.logout();
                self.load()?;
            }
            "address-go" => {
                machines_command(&cmd(
                    "address-go",
                    json!({"id":self.dialog["id"],"address":address}),
                ))?;
                let id = self.dialog["id"].clone();
                self.load()?;
                self.dialog = Value::Null;
                if self.screen.s("kind") == "computer" {
                    if let Some(c) = self.machines.a("computers").iter().find(|c| c["id"] == id) {
                        self.screen["address"] = c["address"].clone();
                    }
                } else {
                    self.logout();
                }
            }
            "rename" => {
                let c = host()?;
                machines_command(&cmd("rename", json!({"id":c["id"],"name":v["name"]})))?;
                self.load()?;
            }
            "second-factor-go" => {
                let code = v.s("code");
                if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
                    self.dialog["invalid"] = true.into();
                    return Err(label("Enter six digits.", "Bitte sechs Ziffern eingeben.").into());
                }
                let code = CString::new(code).unwrap();
                unsafe { rm_live_second_factor(self.view, code.as_ptr(), v.b("remember")) };
                self.dialog = Value::Null;
            }
            "native-unlock" => unsafe { rm_live_unlock_prompt(self.view) },
            "choose" | "set" | "toggle" | "start-fullscreen" => {
                preferences::write(v, &self.machines, &self.prefs)?;
                self.load()?;
            }
            _ => return Err(localized_format!("Unknown action: {}", "Unbekannte Aktion: {}", v.s("do"))),
        }
        Ok(())
    }
}

pub(super) fn sync_language(cx: &mut App) {
    let german = unsafe { rm_viewer_uses_german() };
    if german != remoteman_viewer_app::uses_german() {
        remoteman_viewer_app::set_german(german);
        install_menus(cx);
        cx.refresh_windows();
    }
}

fn install_menus(cx: &mut App) {
    let app_menu = vec![
        MenuItem::action(label("Nearby computers…", "Computer in der Nähe …"), nearby::OpenNearby),
        MenuItem::action(label("Settings…", "Einstellungen …"), settings::OpenSettings),
        MenuItem::action(label("Check for Updates…", "Nach Updates suchen …"), CheckUpdates),
        MenuItem::separator(),
        MenuItem::action(label("Quit Remoteman Viewer", "Remoteman Viewer beenden"), Quit),
    ];
    cx.set_menus(vec![
        Menu {
            name: "Remoteman Viewer".into(),
            items: app_menu,
            disabled: false,
        },
        Menu {
            name: label("Edit", "Bearbeiten").into(),
            items: vec![
                MenuItem::os_action(label("Cut", "Ausschneiden"), text_input::Cut, gpui::OsAction::Cut),
                MenuItem::os_action(label("Copy", "Kopieren"), text_input::Copy, gpui::OsAction::Copy),
                MenuItem::os_action(label("Paste", "Einsetzen"), text_input::Paste, gpui::OsAction::Paste),
                MenuItem::os_action(
                    label("Select All", "Alles auswählen"),
                    text_input::SelectAll,
                    gpui::OsAction::SelectAll,
                ),
            ],
            disabled: false,
        },
    ]);
}

impl Platform for Mac {
    fn init(&mut self, cx: &mut App) {
        let state = self
            .options
            .state
            .as_ref()
            .map(|p| CString::new(p.as_os_str().as_encoded_bytes()).expect("state path"));
        unsafe { rm_library_init(state.as_ref().map_or(ptr::null(), |s| s.as_ptr())) }
        settings::init(cx);
        nearby::init(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_app_quit(|_| {
            unsafe { rm_live_end_all() };
            async {}
        })
        .detach();
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        cx.on_action(|_: &CheckUpdates, _| unsafe { rm_release_check() });
        remoteman_viewer_app::set_german(unsafe { rm_viewer_uses_german() });
        install_menus(cx);
        cx.activate(true);
    }

    fn start(&mut self, _: Notify) -> Result<(), String> {
        self.load()
    }
    fn shown(&mut self, w: &mut Window) -> Result<(), String> {
        let handle = w.window_handle().map_err(|e| e.to_string())?;
        let RawWindowHandle::AppKit(raw) = handle.as_raw() else {
            return Err(label("AppKit window unavailable.", "AppKit-Fenster fehlt.").into());
        };
        self.view = raw.ns_view.as_ptr();
        if let Some(id) = &self.window_computer {
            self.sessions.borrow_mut().views.insert(id.clone(), self.view);
            if let Some(request) = self.request.take()
                && let Err(message) = self.request_session(request.computer.clone(), request.start)
            {
                self.show_connecting(&request.computer, "");
                self.screen["kind"] = "problem".into();
                self.screen["problem"] = json!({"kind":"ended","said":message});
            }
            return Ok(());
        }
        unsafe { rm_launcher_window(self.view) };
        if let Some(name) = self.options.computer.take() {
            let mut rows = self
                .machines
                .a("computers")
                .iter()
                .filter(|c| c.s("name") == name);
            if let (Some(c), None) = (rows.next(), rows.next()) {
                self.request_session(c.clone(), SessionStart::CommandLine)?;
            } else {
                self.toast = Some(localized_format!(
                    "There is no unique computer named “{name}”. Choose a computer from the list.", "„{name}“ ist nicht eindeutig in der Computerliste. Bitte wähle einen Computer aus."
                ));
            }
        }
        Ok(())
    }
    fn bounds(&self, cx: &App) -> Option<(Option<DisplayId>, Bounds<Pixels>)> {
        let screen = cx.primary_display()?.bounds().size;
        Some((
            None,
            Bounds::centered(
                None,
                size(
                    px(1100.).min(screen.width - px(64.)),
                    px(720.).min(screen.height - px(100.)),
                ),
                cx,
            ),
        ))
    }
    fn state(&mut self) -> Option<Value> {
        // The launcher settings view owns navigation while it is visible.
        if !matches!(self.settings_page, SettingsPage::Closed) || self.session_finished() {
            return None;
        }
        if self.screen.s("kind") == "session" {
            return Some(
                json!({"screen":self.screen, "effects":std::mem::take(&mut self.effects)}),
            );
        }
        let mut state = self.machines.clone();
        let notice = self
            .toast
            .as_deref()
            .or_else(|| self.prefs.get("error").and_then(Value::as_str))
            .or_else(|| Some(self.machines.s("notice")).filter(|t| !t.is_empty()));
        state["toast"] = json!(notice);
        state["sessionWindow"] = self.window_computer.is_some().into();
        state["screen"] = self.screen.clone();
        state["dialog"] = self.dialog.clone();
        state["effects"] = json!(std::mem::take(&mut self.effects));
        preferences::fill(&mut state, &self.prefs);
        Some(state)
    }
    fn launcher(&self) -> bool {
        self.window_computer.is_none()
    }
    fn discovery(&self) -> Option<&str> {
        self.machines.get("discovery").and_then(Value::as_str)
    }
    fn foreground_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) -> Option<AnyElement> {
        if matches!(self.settings_page, SettingsPage::Closed) {
            return None;
        }
        let viewer = cx.entity().downgrade();
        let page = self
            .settings_view
            .get_or_insert_with(|| cx.new(|cx| settings::Settings::new(viewer, window, cx)));
        match std::mem::replace(&mut self.settings_page, SettingsPage::Visible) {
            SettingsPage::Open(destination) => page.update(cx, |s, cx| s.show(destination, window, cx)),
            SettingsPage::Notice(title, detail) => {
                drop(window.prompt(gpui::PromptLevel::Info, title, Some(detail), &["OK"], cx));
            }
            _ => {}
        }
        Some(page.clone().into_any_element())
    }
    fn thumbnail(&self, id: &str) -> Option<Arc<Image>> {
        self.thumbnails
            .current
            .get(id)
            .map(|thumbnail| Arc::clone(&thumbnail.image))
    }
    fn command(&mut self, v: &Value) -> bool {
        if let Err(e) = self.perform(v) {
            if self.dialog.is_object() {
                self.dialog["problem"] = e.into();
            } else {
                self.toast = Some(e)
            }
        }
        true
    }
    fn tick_interval(&self) -> Duration {
        Duration::from_millis(250)
    }

    fn tick(&mut self, owner: &mut Window, cx: &mut App) -> bool {
        if self.session_finished() {
            self.close(owner);
            owner.remove_window();
            return false;
        }
        let mut changed = false;
        if self.window_computer.is_none() {
            let pending = std::mem::take(&mut self.sessions.borrow_mut().pending);
            for request in pending {
                let id = request.computer.s("id").to_owned();
                let options = Options { computer: None, state: self.options.state.clone() };
                let shared = window_options(&options);
                let mut session = Mac::new(options);
                session.window_computer = Some(id.clone());
                session.sessions = Rc::clone(&self.sessions);
                session.request = Some(request);
                let opening = remoteman_viewer_app::open_viewer_window(shared, Box::new(session), cx, |v, w, _| {
                    v.close(w);
                    true
                });
                // The window opens after this tick: a failure is a notice the next tick shows.
                let sessions = Rc::clone(&self.sessions);
                cx.spawn(async move |_| {
                    if let Err(message) = opening.await {
                        let mut sessions = sessions.borrow_mut();
                        sessions.views.remove(&id);
                        sessions.notices.push_back(localized_format!("Could not open the session window. {message}", "Das Sitzungsfenster konnte nicht geöffnet werden. {message}"));
                    }
                })
                .detach();
            }
            if let Some(message) = self.sessions.borrow_mut().notices.pop_front() {
                self.toast = Some(message);
                changed = true;
            }
        }
        self.thumbnails.evict(cx);
        if self.nearby_window.is_some_and(|window| window.read(cx).is_err()) {
            self.nearby_window = None;
        }
        if let Some(outcome) = self.nearby_opening.as_ref().and_then(|slot| slot.borrow_mut().take()) {
            self.nearby_opening = None;
            match outcome {
                Ok(window) => self.nearby_window = Some(window),
                Err(message) => {
                    drop(owner.prompt(gpui::PromptLevel::Warning, &message, None, &["OK"], cx));
                }
            }
        }
        if std::mem::take(&mut self.open_nearby_requested) {
            if let Some(window) = self.nearby_window {
                let _ = window.update(cx, |_, window, _| window.activate_window());
            } else if self.nearby_opening.is_none() {
                let opening = nearby::NearbyWindow::open(owner, self.view, cx);
                let slot = Rc::new(RefCell::new(None));
                self.nearby_opening = Some(Rc::clone(&slot));
                cx.spawn(async move |_| {
                    *slot.borrow_mut() = Some(opening.await);
                })
                .detach();
            }
        }
        changed |= self.poll_wake(Instant::now());
        changed |= self.poll_session();
        // Another VM or the launcher can still be key when the first frame arrives.
        if self.start_fullscreen_pending && self.screen.s("kind") == "session" {
            if owner.is_fullscreen() {
                self.start_fullscreen_pending = false;
            } else if owner.is_window_active() {
                self.start_fullscreen_pending = false;
                unsafe { rm_enter_session_fullscreen(self.view) };
            }
        }
        if self.window_computer.is_none() && self.revision.1 != unsafe { rm_settings_revision() } {
            sync_language(cx);
        }
        if (self.active.is_none() || self.nearby_window.is_some())
            && self.revision != unsafe { (rm_machines_revision(), rm_settings_revision()) }
        {
            if let Err(e) = self.load() {
                self.toast = Some(e);
            }
            changed = true;
        }
        if let Some(window) = self.nearby_window {
            let _ = window.update(cx, |view, _, cx| view.sync(&self.machines, cx));
        }
        changed
    }
    fn close(&mut self, _: &Window) -> i32 {
        if let Some(id) = self.window_computer.take() {
            if let Err(error) = self.return_to_launcher(false) { self.toast = Some(error); }
            let mut sessions = self.sessions.borrow_mut();
            sessions.views.remove(&id);
            if let Some(message) = self.toast.take() { sessions.notices.push_back(message); }
            drop(sessions);
            if !self.view.is_null() { unsafe { rm_remove_session_window(self.view) }; }
        }
        0
    }
    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
    fn say(&self, _: &str) {}
}

fn session(_: &mut Viewer, _: &mut Window, _: &mut Context<Viewer>) -> AnyElement {
    // AppKit composites the session controls directly over the Metal picture.
    div().into_any_element()
}

fn window_options(options: &Options) -> remoteman_viewer_app::Options {
    remoteman_viewer_app::Options {
        theme: ThemeFlavor::System,
        window: None,
        engine: vec![],
        state: options.state.clone().unwrap_or_default(),
        app_id: None,
        session: Some(session),
    }
}

pub fn run() {
    let options = Options::parse();
    let app = gpui_platform::application();
    app.on_reopen(|_| unsafe { rm_show_launcher() });
    app.run(move |cx| {
        text_input::bind_keys(cx);
        let shared = window_options(&options);
        let mut mac = Mac::new(options);
        mac.init(cx);
        let opening = remoteman_viewer_app::open_viewer_window(shared, Box::new(mac), cx, |_, _, _| {
            unsafe { rm_hide_launcher() };
            false
        });
        cx.spawn(async move |cx| {
            let opened = opening.await;
            cx.update(|cx| match opened {
                Ok(window) => cx.set_global(Launcher(window)),
                Err(error) => {
                    eprintln!("Das Viewer-Fenster konnte nicht geöffnet werden. {error}");
                    cx.quit();
                }
            });
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirms_only_completed_first_pairings_with_the_saved_fingerprint() {
        let mut mac = Mac::new(Options {
            computer: None,
            state: None,
        });
        let computer = json!({"id":"a","name":"127.0.0.1","address":"127.0.0.1","pairing":true});
        mac.active = Some(computer.clone());
        mac.confirm_first_pairing = true;
        let fingerprint = "1234 5678 90AB CDEF";
        let confirmed = json!({"phase":"streaming","pairedFingerprint":fingerprint});

        mac.screen = json!({"kind":"connecting"});
        assert!(mac.completed_pairing(&confirmed).is_none());
        mac.screen = json!({"kind":"session"});
        assert!(
            mac.completed_pairing(&json!({"phase":"failed","pairedFingerprint":fingerprint}))
                .is_none()
        );
        assert!(
            mac.completed_pairing(&json!({"phase":"streaming"}))
                .is_none()
        );
        let (original, key) = mac.completed_pairing(&confirmed).unwrap();
        assert_eq!(original, computer);

        mac.machines = json!({"computers":[{
            "id":"a","address":"127.0.0.1","name":"Werkstatt","paired":"9. Dez. 2026","key":"ABCD"} ]});
        mac.announce_pairing(&original, &key);
        assert!(mac.toast.is_none());
        mac.machines["computers"][0]["key"] = fingerprint.into();
        mac.announce_pairing(&original, &key);
        assert_eq!(
            mac.toast.as_deref(),
            Some(label("Paired with “Werkstatt” · Fingerprint 1234 5678 90AB CDEF", "„Werkstatt“ gekoppelt · Fingerabdruck 1234 5678 90AB CDEF"))
        );

        mac.confirm_first_pairing = false;
        assert!(mac.completed_pairing(&confirmed).is_none());
    }

    #[test]
    fn save_computer_for_later_pairing() {
        let state =
            std::env::temp_dir().join(format!("remoteman-test-pair-{}", std::process::id()));
        std::fs::create_dir(&state).unwrap();
        let raw_state = CString::new(state.as_os_str().as_encoded_bytes()).unwrap();
        unsafe { rm_library_init(raw_state.as_ptr()) };
        let mut mac = Mac::new(Options {
            computer: None,
            state: Some(state.clone()),
        });
        mac.perform(&cmd("pair", Value::Null)).unwrap();
        mac.command(&cmd("pair-save", json!({"address":"127.0.0.1:0"})));
        assert_eq!(mac.dialog.s("kind"), "pair");
        assert_eq!(mac.dialog.s("problem"), if unsafe { rm_viewer_uses_german() } {
            "Bitte gib einen gültigen Hostnamen oder eine gültige Adresse ein."
        } else { "Enter a valid hostname or address." });

        mac.perform(&cmd(
            "pair-save",
            json!({"address":"fixture.example", "name":"  Werkstatt  "}),
        ))
        .unwrap();
        assert_eq!(mac.screen.s("kind"), "computers");
        assert!(mac.dialog.is_null() && mac.active.is_none());
        assert!(mac.machines.s("target").is_empty());
        assert!(!state.join("client").exists());
        let saved = mac.machines.a("computers")[0].clone();
        assert_eq!(saved.s("name"), "Werkstatt");
        assert!(saved.b("pairing"));

        mac.perform(&cmd("pair", Value::Null)).unwrap();
        mac.command(&cmd(
            "pair-save",
            json!({"address":"FIXTURE.example:7791", "name":"Duplikat"}),
        ));
        assert_eq!(mac.dialog.s("kind"), "pair");
        assert_eq!(mac.dialog.s("problem"), if unsafe { rm_viewer_uses_german() } {
            "Diese Adresse gehört bereits zu einem gespeicherten Computer."
        } else { "A saved computer already uses this address." });
        assert_eq!(mac.machines.a("computers"), &[saved.clone()]);

        // The native library selects this same record when pairing is started later. The
        // network and AppKit session start belong to the caller, so they are absent here.
        machines_command(&cmd(
            "pair-go",
            json!({"address":"FIXTURE.example:7791", "name":"Duplikat"}),
        ))
        .unwrap();
        mac.load().unwrap();
        assert_eq!(mac.machines.s("target"), saved.s("id"));
        assert_eq!(mac.machines.a("computers"), &[saved]);

        machines_command(&cmd(
            "pair-go",
            json!({"address":"[::1]:28791", "name":"  "}),
        ))
        .unwrap();
        mac.load().unwrap();
        let address_named = &mac.machines.a("computers")[1];
        assert_eq!(address_named.s("id"), mac.machines.s("target"));
        assert_eq!(address_named.s("name"), "[::1]:28791");
        assert!(address_named.b("pairing"));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn thumbnail_replacement_uses_new_content_and_forgetting_evicts_it() {
        let path = std::env::temp_dir().join(format!(
            "remoteman-test-thumbnail-{}.jpg",
            std::process::id()
        ));
        let snapshot =
            |stamp| json!({"computers":[{"id":"test","thumbnail":{"path":path,"stamp":stamp}}]});
        let mut thumbnails = Thumbnails::default();
        std::fs::write(&path, b"first picture").unwrap();
        thumbnails.update(&snapshot(1));
        let original = Arc::clone(&thumbnails.current["test"].image);
        thumbnails.update(&snapshot(1));
        assert!(Arc::ptr_eq(&original, &thumbnails.current["test"].image));

        std::fs::write(&path, b"replacement picture").unwrap();
        thumbnails.update(&snapshot(2));
        let replacement = thumbnails.current["test"].image.id();
        assert_ne!(original.id(), replacement);
        assert_eq!(thumbnails.retired[0].id(), original.id());

        std::fs::remove_file(&path).unwrap();
        thumbnails.update(&json!({"computers":[]}));
        assert!(thumbnails.current.is_empty());
        assert_eq!(thumbnails.retired[1].id(), replacement);
    }

    #[test]
    fn concurrent_connections_reserve_one_window_per_computer() {
        let mut mac = Mac::new(Options { computer: None, state: None });
        let active = json!({"id":"a","name":"Werkstatt","address":"werkstatt.test"});
        let other = json!({"id":"b","name":"Büro","address":"buero.test"});
        mac.machines = json!({"computers":[active,other]});
        mac.perform(&cmd("connect", json!({"address":"werkstatt.test"}))).unwrap();
        mac.perform(&cmd("settings", Value::Null)).unwrap();
        mac.perform(&cmd("open-nearby", Value::Null)).unwrap();
        mac.perform(&cmd("computers", Value::Null)).unwrap();
        assert_eq!(mac.screen.s("kind"), "computers");
        assert!(mac.open_nearby_requested);
        assert!(matches!(mac.settings_page, SettingsPage::Closed));
        mac.perform(&cmd("connect", json!({"address":"buero.test"}))).unwrap();
        mac.perform(&cmd("wake", json!({"address":"werkstatt.test"}))).unwrap();
        let sessions = mac.sessions.borrow();
        assert_eq!(sessions.views.len(), 2);
        assert_eq!(sessions.pending.len(), 2);
        assert_eq!(sessions.pending[0].computer, other);
        assert_eq!(sessions.pending[1].computer, active);
    }

    #[test]
    fn waking_waits_and_can_be_cancelled() {
        let mut mac = Mac::new(Options {
            computer: None,
            state: None,
        });
        let computer = json!({"id":"a","name":"Testrechner","address":"127.0.0.1:28791"});
        let now = Instant::now();
        mac.wait_for_wake(&computer, now);

        assert_eq!(mac.screen.s("kind"), "connecting");
        assert_eq!(mac.screen.s("address"), computer.s("address"));
        assert!(!mac.poll_wake(now + Duration::from_secs(9)));
        assert!(mac.active.is_none());

        mac.logout();
        assert_eq!(mac.screen.s("kind"), "computers");
        assert!(!mac.poll_wake(now + Duration::from_secs(10)));
        assert!(mac.active.is_none());
    }
}
