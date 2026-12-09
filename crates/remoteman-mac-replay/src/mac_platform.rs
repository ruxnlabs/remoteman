// The shared launcher owns navigation, fields and dialogs. AppKit owns the
// session's video/input view and the secure host-password prompt.
use crate::settings;
use clap::Parser;
use gpui::{
    AnyElement, App, Bounds, Context, DisplayId, Image, ImageFormat, KeyBinding, Menu,
    MenuItem, Pixels, Window, actions, div, prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remoteman_ui::{ThemeFlavor, text_input};
use remoteman_viewer_app::{J, Notify, Platform, Viewer, cmd};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    fn rm_release_feed_enabled() -> bool;
    fn rm_release_check();
    fn rm_library_init(state: *const c_char);
    fn rm_machines_read() -> *mut c_char;
    fn rm_machines_revision() -> u64;
    fn rm_machines_command(command: *const c_char) -> *mut c_char;
    fn rm_settings_revision() -> u64;
    fn rm_settings_read() -> *mut c_char;
    fn rm_live_start(view: *mut c_void, id: *const c_char) -> *mut c_char;
    fn rm_live_status() -> *mut c_char;
    fn rm_live_second_factor(code: *const c_char, remember: bool);
    fn rm_live_unlock_prompt();
    fn rm_live_end();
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
        .ok_or_else(|| "Die Daten des Viewers konnten nicht gelesen werden.".to_owned())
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

struct Mac {
    options: Options,
    view: *mut c_void,
    machines: Value,
    thumbnails: Thumbnails,
    prefs: Value,
    screen: Value,
    dialog: Value,
    active: Option<Value>,
    confirm_first_pairing: bool,
    waking: Option<PendingWake>,
    toast: Option<String>,
    revision: (u64, u64),
    settings_requested: Option<settings::Destination>,
    effects: Vec<Value>,
}

impl Mac {
    fn new(options: Options) -> Self {
        Self {
            options,
            view: ptr::null_mut(),
            machines: json!({}),
            thumbnails: Thumbnails::default(),
            prefs: Value::Null,
            screen: json!({"kind":"computers"}),
            dialog: Value::Null,
            active: None,
            confirm_first_pairing: false,
            waking: None,
            toast: None,
            revision: (0, 0),
            settings_requested: None,
            effects: vec![],
        }
    }

    fn load(&mut self) -> Result<(), String> {
        let revision = unsafe { (rm_machines_revision(), rm_settings_revision()) };
        let machines = read(unsafe { rm_machines_read() })?;
        self.prefs = read(unsafe { rm_settings_read() })?;
        self.thumbnails.update(&machines);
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
        if self.active.take().is_some() {
            unsafe { rm_live_end() }
        }
        self.screen = json!({"kind":"computers"});
        self.dialog = Value::Null;
        self.effects
            .push(cmd("title", json!({"text":"Remoteman Viewer"})));
    }

    fn start_session(&mut self, computer: Value, from_launcher: bool) -> Result<(), String> {
        self.logout();
        let id = CString::new(computer.s("id")).map_err(|_| "Ungültige Rechnerkennung.")?;
        self.show_connecting(&computer, "");
        if let Some(message) = take(unsafe { rm_live_start(self.view, id.as_ptr()) }) {
            self.screen["kind"] = "problem".into();
            self.screen["problem"] = json!({"kind":"ended","said":message});
        } else {
            self.confirm_first_pairing =
                from_launcher && computer.b("pairing") && computer.s("paired").is_empty();
            self.active = Some(computer);
        }
        Ok(())
    }

    fn show_connecting(&mut self, computer: &Value, message: &str) {
        self.toast = None;
        let name = computer.s("name");
        self.effects.push(cmd(
            "title",
            json!({"text":format!("{name} · Remoteman Viewer")}),
        ));
        self.screen = json!({"kind":"connecting","address":computer["address"],"name":name,"message":message});
    }

    fn wait_for_wake(&mut self, computer: &Value, now: Instant) {
        self.logout();
        self.show_connecting(
            computer,
            "Wecksignal gesendet. Der Verbindungsversuch startet in 10 Sekunden.",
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
            .ok_or("Der Rechner wurde während des Aufweckens entfernt oder seine Adresse wurde geändert.")?;
        self.start_session(computer, true)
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
            self.toast = Some(format!(
                "„{}“ gekoppelt · Fingerabdruck {fingerprint}",
                record.s("name")
            ));
        }
    }

    fn return_to_launcher(&mut self, cancelled: bool) -> Result<(), String> {
        let completed =
            if !cancelled && self.confirm_first_pairing && self.screen.s("kind") == "session" {
                read(unsafe { rm_live_status() })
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
        let Ok(s) = read(unsafe { rm_live_status() }) else {
            return false;
        };
        if s.b("disconnectRequested") {
            if let Err(message) = self.return_to_launcher(false) {
                self.toast = Some(message);
            }
            return true;
        }
        let mut screen = json!({"name":c["name"],"address":c["address"],"message":s["message"]});
        let mut dialog = Value::Null;
        match s.s("phase") {
            "connecting" => {
                screen["kind"] = "connecting".into();
                if let Some(left) = s["secondFactor"].as_i64() {
                    let problem = if left >= 0 {
                        format!("Code ungültig. Verbleibende Versuche: {left}.")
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
                if let Some(name) = s["name"]
                    .as_str()
                    .filter(|name| !name.is_empty() && *name != c.s("name"))
                {
                    c["name"] = name.into();
                    screen["name"] = name.into();
                    self.effects.push(cmd(
                        "title",
                        json!({"text":format!("{name} · Remoteman Viewer")}),
                    ));
                }
                if self.screen.s("kind") != "session"
                    && self.prefs.o("values").s("gpui.startFullscreen") == "true"
                {
                    self.effects.push(cmd("start-fullscreen", Value::Null));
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
        if self.screen == screen && self.dialog == dialog {
            return false;
        }
        self.screen = screen;
        self.dialog = dialog;
        true
    }

    fn perform(&mut self, v: &Value) -> Result<(), String> {
        let address = v.s("address");
        let host = || {
            self.computer(address)
                .ok_or_else(|| "Dieser Rechner ist nicht mehr in der Liste.".to_owned())
        };
        match v.s("do") {
            "dark" => {}
            "discover" | "stop-discovery" => {
                machines_command(v)?;
                self.load()?;
            }
            "back" | "cancel-connect" | "disconnect" => {
                self.return_to_launcher(v.s("do") == "cancel-connect")?
            }
            "settings" | "mac-settings" => {
                self.settings_requested = Some(if address.is_empty() {
                    settings::Destination::Current
                } else {
                    settings::Destination::Computer(host()?.s("id").to_owned())
                });
            }
            "computer" => {
                let c = host()?;
                self.load()?;
                self.screen = json!({"kind":"computer","address":c["address"]});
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
                    .ok_or("Der gespeicherte Rechner wurde nicht gefunden.")?;
                self.start_session(c, true)?;
            }
            "pair-save" => {
                machines_command(v)?;
                self.load()?;
                self.dialog = Value::Null;
            }
            "connect" => self.start_session(host()?, true)?,
            "wake" | "wake-only" => {
                let c = host()?;
                machines_command(&cmd("wake", json!({"id":c["id"],"address":c["address"]})))?;
                if v.s("do") == "wake" {
                    self.wait_for_wake(&c, Instant::now());
                } else {
                    self.toast = Some(format!("Wecksignal an {} gesendet.", c.s("name")));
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
                    return Err("Bitte sechs Ziffern eingeben.".into());
                }
                let code = CString::new(code).unwrap();
                unsafe { rm_live_second_factor(code.as_ptr(), v.b("remember")) };
                self.dialog = Value::Null;
            }
            "native-unlock" => unsafe { rm_live_unlock_prompt() },
            "choose" | "set" | "toggle" | "start-fullscreen" => {
                preferences::write(v, &self.machines, &self.prefs)?;
                self.load()?;
            }
            _ => return Err(format!("Unbekannte Aktion: {}", v.s("do"))),
        }
        Ok(())
    }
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
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_app_quit(|_| {
            unsafe { rm_live_end() };
            async {}
        })
        .detach();
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        let mut app_menu = vec![MenuItem::action(
            "Einstellungen …",
            settings::OpenSettings,
        )];
        if unsafe { rm_release_feed_enabled() } {
            cx.on_action(|_: &CheckUpdates, _| unsafe { rm_release_check() });
            app_menu.push(MenuItem::action("Nach Updates suchen …", CheckUpdates));
        }
        app_menu.push(MenuItem::separator());
        app_menu.push(MenuItem::action("Remoteman Viewer beenden", Quit));
        cx.set_menus(vec![
            Menu {
                name: "Remoteman Viewer".into(),
                items: app_menu,
            },
            Menu {
                name: "Bearbeiten".into(),
                items: vec![
                    MenuItem::os_action("Ausschneiden", text_input::Cut, gpui::OsAction::Cut),
                    MenuItem::os_action("Kopieren", text_input::Copy, gpui::OsAction::Copy),
                    MenuItem::os_action("Einsetzen", text_input::Paste, gpui::OsAction::Paste),
                    MenuItem::os_action(
                        "Alles auswählen",
                        text_input::SelectAll,
                        gpui::OsAction::SelectAll,
                    ),
                ],
            },
        ]);
        cx.activate(true);
    }

    fn start(&mut self, _: Notify) -> Result<(), String> {
        self.load()
    }
    fn shown(&mut self, w: &mut Window) -> Result<(), String> {
        let handle = w.window_handle().map_err(|e| e.to_string())?;
        let RawWindowHandle::AppKit(raw) = handle.as_raw() else {
            return Err("AppKit-Fenster fehlt.".into());
        };
        self.view = raw.ns_view.as_ptr();
        if let Some(name) = self.options.computer.take() {
            let mut rows = self
                .machines
                .a("computers")
                .iter()
                .filter(|c| c.s("name") == name);
            if let (Some(c), None) = (rows.next(), rows.next()) {
                self.start_session(c.clone(), false)?;
            } else {
                self.toast = Some(format!(
                    "„{name}“ ist nicht eindeutig in der Rechnerliste. Bitte einen Rechner auswählen."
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
        state["screen"] = self.screen.clone();
        state["dialog"] = self.dialog.clone();
        state["effects"] = json!(std::mem::take(&mut self.effects));
        preferences::fill(&mut state, &self.prefs);
        Some(state)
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

    fn tick(&mut self, _: &mut Window, cx: &mut App) -> bool {
        self.thumbnails.evict(cx);
        if let Some(destination) = self.settings_requested.take() {
            cx.defer(move |cx| settings::open(destination, cx));
        }
        if self.poll_wake(Instant::now()) {
            return true;
        }
        let session_changed = self.poll_session();
        if self.active.is_none()
            && self.revision != unsafe { (rm_machines_revision(), rm_settings_revision()) }
        {
            if let Err(e) = self.load() {
                self.toast = Some(e);
            }
            return true;
        }
        session_changed
    }
    fn effect(&mut self, e: &Value, window: &mut Window) -> bool {
        match e.s("do") {
            "start-fullscreen" => {
                if !window.is_fullscreen() {
                    window.toggle_fullscreen()
                }
                true
            }
            _ => false,
        }
    }
    fn close(&mut self, _: &Window) -> i32 {
        self.logout();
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

pub fn run() {
    let options = Options::parse();
    let shared = remoteman_viewer_app::Options {
        theme: ThemeFlavor::System,
        window: None,
        engine: vec![],
        state: options.state.clone().unwrap_or_default(),
        app_id: None,
        session: Some(session),
    };
    remoteman_viewer_app::run(shared, Box::new(Mac::new(options)));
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
            Some("„Werkstatt“ gekoppelt · Fingerabdruck 1234 5678 90AB CDEF")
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
        assert!(mac.dialog.s("problem").contains("gültige Adresse"));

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
        assert!(mac.dialog.s("problem").contains("bereits"));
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
