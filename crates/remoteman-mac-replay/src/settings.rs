// The GPUI controls edit the values used by the native session and input code.
use crate::mac::take;
use gpui::{
    App, Context, Div, FocusHandle, FontWeight, KeyBinding, WeakEntity, Window, actions, div,
    prelude::*,
};
use remoteman_ui::{
    BackdropMode, CustomThemeColors, Palette,
    components::{BtnKind, card, card_header, clickable_btn, setting_row, stepper, toggle_switch},
};
use remoteman_viewer_app::{Viewer, cmd, label};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::{CString, c_char},
};

unsafe extern "C" {
    fn rm_settings_revision() -> u64;
    fn rm_settings_read() -> *mut c_char;
    fn rm_settings_write(key: *const c_char, value: *const c_char) -> *mut c_char;
    fn rm_settings_computer_write(
        id: *const c_char,
        key: *const c_char,
        value: *const c_char,
    ) -> *mut c_char;
}

actions!(remoteman_settings, [OpenSettings, CloseSettings]);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &OpenSettings, cx| {
        cx.defer(|cx| {
            if let Some(window) = crate::mac::launcher(cx) {
                let _ = window.update(cx, |viewer, window, cx| {
                    viewer.command(&cmd("settings", Value::Null), window, cx);
                });
            }
        });
    });
    cx.bind_keys([
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-w", CloseSettings, Some("RemotemanSettings")),
        KeyBinding::new("escape", CloseSettings, Some("RemotemanSettings")),
    ]);
}

pub(super) enum Destination {
    Current,
    Computer(String),
}

#[derive(Default, Deserialize)]
struct Snapshot {
    values: HashMap<String, String>,
    computers: Vec<Computer>,
    folder: String,
    screens: Vec<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Computer {
    id: String,
    name: String,
    address: String,
    authentication: String,
    attach_only: bool,
    wake: bool,
    can_wake: bool,
    screen: String,
    placement: String,
    size: i32,
    side: i32,
    bitrate: i32,
    sound: bool,
    clipboard: bool,
    quality: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Session,
    Input,
    Sharing,
    Computers,
}

pub(super) struct Settings {
    viewer: WeakEntity<Viewer>,
    return_focus: Option<FocusHandle>,
    tab: Tab,
    data: Snapshot,
    revision: u64,
    computer: Option<String>,
    error: Option<String>,
    focus: FocusHandle,
}

pub(super) const PROFILE: &str = "gpui.pictureProfile";
pub(super) type ChoiceEntry = (&'static str, &'static str, &'static str);
pub(super) const COMPUTER_PROFILES: &[ChoiceEntry] = &[
    ("default", "Global default", "Globale Vorgabe"),
    ("desktop", "Desktop & Code", "Desktop & Code"),
    ("latency", "Low latency", "Geringe Latenz"),
    ("balanced", "Balanced", "Ausgewogen"),
    ("best", "Best image quality", "Beste Bildqualität"),
    ("games", "Games", "Spiele"),
];
pub(super) const GLOBAL_PROFILES: &[ChoiceEntry] = COMPUTER_PROFILES.split_at(1).1;

/// The theme and accent chosen for the launcher (Settings → Appearance), for a window of the app's
/// own that has no backdrop behind it.
pub(super) fn solid_palette(window: &Window) -> Palette {
    let snapshot: Snapshot = take(unsafe { rm_settings_read() })
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let value = |key: &str| snapshot.values.get(key).map_or("", String::as_str);
    let (flavor, _, accent) = remoteman_ui::theme::look_of(value("look.theme"), value("look.backdrop"), value("look.accent"));
    Palette::build(flavor, accent, BackdropMode::Solid, &CustomThemeColors::default(), window.appearance())
}

pub(super) fn store(computer: Option<&str>, key: &str, value: &str) -> Option<String> {
    let key = CString::new(key).expect("preference name");
    let value = CString::new(value).expect("preference value");
    let raw = if let Some(id) = computer {
        let id = CString::new(id).expect("computer UUID");
        unsafe { rm_settings_computer_write(id.as_ptr(), key.as_ptr(), value.as_ptr()) }
    } else {
        unsafe { rm_settings_write(key.as_ptr(), value.as_ptr()) }
    };
    take(raw)
}

impl Settings {
    pub(super) fn new(
        viewer: WeakEntity<Viewer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |s: &mut Self, window, cx| {
            if window.is_window_active() && s.focus.contains_focused(window, cx) {
                s.reload();
                cx.notify();
            }
        })
        .detach();
        Self {
            tab: Tab::Session,
            data: Snapshot::default(),
            revision: 0,
            computer: None,
            error: None,
            focus: cx.focus_handle(),
            return_focus: None,
            viewer,
        }
    }

    pub(super) fn show(
        &mut self,
        destination: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
            self.focus.focus(window, cx);
        }
        if let Destination::Computer(id) = destination {
            self.tab = Tab::Computers;
            self.computer = Some(id);
        }
        self.reload();
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.return_focus.take() {
            focus.focus(window, cx);
        }
        let _ = self.viewer.update(cx, |viewer, cx| {
            viewer.command(&cmd("close-settings", Value::Null), window, cx);
        });
    }

    fn reload(&mut self) {
        self.revision = unsafe { rm_settings_revision() };
        let snapshot = take(unsafe { rm_settings_read() })
            .and_then(|s| serde_json::from_str::<Snapshot>(&s).ok());
        if let Some(data) = snapshot {
            if !data
                .computers
                .iter()
                .any(|c| Some(&c.id) == self.computer.as_ref())
            {
                self.computer = data.computers.first().map(|c| c.id.clone());
            }
            self.data = data;
        } else {
            self.error = Some(label("Could not read settings.", "Einstellungen konnten nicht gelesen werden.").into());
        }
    }

    fn set(&mut self, computer: Option<&str>, key: &str, value: &str, cx: &mut Context<Self>) {
        self.error = store(computer, key, value);
        if key == "gpui.language" { crate::mac::sync_language(cx); }
        self.reload();
        cx.notify();
        cx.refresh_windows();
    }

    fn value(&self, key: &str) -> &str {
        self.data.values.get(key).map(String::as_str).unwrap_or("")
    }

    fn flag(
        &self,
        key: &'static str,
        title: &str,
        detail: &str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let on = self.value(key) == "true";
        let control = toggle_switch(
            key,
            on,
            true,
            p,
            cx.listener(move |s, _, _, cx| {
                s.set(None, key, if on { "false" } else { "true" }, cx);
            }),
        );
        setting_row(title, detail, control.into_any_element(), p)
    }

    fn choice(
        &self,
        key: &'static str,
        title: &str,
        detail: &str,
        options: &[(&'static str, &'static str)],
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut group = div().flex().gap_1();
        for &(value, label) in options {
            let kind = if self.value(key) == value {
                BtnKind::Primary
            } else {
                BtnKind::Secondary
            };
            group = group.child(clickable_btn(
                format!("{key}-{value}"),
                label,
                kind,
                true,
                p,
                cx.listener(move |s, _, _, cx| s.set(None, key, value, cx)),
            ));
        }
        setting_row(title, detail, group.into_any_element(), p)
    }

    fn session(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                card(p)
                    .child(card_header(label("Language", "Sprache"), None, p))
                    .child(self.choice(
                        "gpui.language",
                        label("Viewer language", "Sprache des Viewers"),
                        label("Follow the macOS language preference or always use English.", "Verwende die macOS-Spracheinstellung oder immer Englisch."),
                        &[("system", label("System default", "Systemvorgabe")), ("en", "English")],
                        p,
                        cx,
                    )),
            )
            .child(
                card(p)
                    .child(card_header(label("Session window", "Sitzungsfenster"), None, p))
                    .child(self.flag(
                        "gpui.startFullscreen",
                        label("Start in full screen", "Im Vollbild starten"),
                        label("Open new sessions in full screen.", "Öffnet neue Sitzungen im Vollbild."),
                        p,
                        cx,
                    ))
                    .child(self.choice(
                        "windowControls",
                        label("Window controls", "Bedienelemente im Fenster"),
                        label("In full screen, the toolbar appears at the top of the display.", "Im Vollbild erscheint die Leiste am oberen Bildrand."),
                        &[("slideIn", label("On hover", "Bei Hover")), ("titleBar", label("Always visible", "Immer sichtbar"))],
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "gpui.previewOnDisconnect",
                        label("Save a preview on disconnect", "Vorschaubild beim Trennen speichern"),
                        label("Show the last video frame on the computer's card.", "Verwendet das letzte Videobild als Vorschau auf der Computerkarte."),
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "showFiguresAtStart",
                        label("Show statistics when connecting", "Statistik beim Verbinden anzeigen"),
                        label("Display session statistics over the picture.", "Zeigt die Sitzungswerte über dem Bild."),
                        p,
                        cx,
                    )),
            )
            .child(
                card(p)
                    .child(card_header(label("Video", "Bildübertragung"), None, p))
                    .child(self.profile_choices(None, p, cx))
                    .child(self.flag(
                        "picture.fullRefresh",
                        label("Request the monitor’s refresh rate", "Bildwiederholrate des Monitors anfordern"),
                        label("When off, the requested rate is limited to 60 Hz.", "Ausgeschaltet wird die Anforderung auf 60 Hz begrenzt."),
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "picture.hdr",
                        label("Request HDR", "HDR anfordern"),
                        label("For computers and displays that support HDR.", "Für Computer und Bildschirme, die HDR unterstützen."),
                        p,
                        cx,
                    )),
            )
    }

    fn input(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        const SPEED: &str = "input.scrollSpeed";
        let speed = self
            .value(SPEED)
            .parse::<f64>()
            .unwrap_or(0.5)
            .clamp(0., 1.);
        let adjust = |delta: f64| {
            cx.listener(move |s: &mut Self, _, _, cx| {
                s.set(
                    None,
                    SPEED,
                    &format!("{:.2}", (speed + delta).clamp(0., 1.)),
                    cx,
                );
            })
        };
        let speed_control = stepper(
            "speed",
            &format!("{:.2}×", 4f64.powf((speed - 0.5) * 2.0)),
            speed > 0.,
            speed < 1.,
            p,
            adjust(-0.1),
            adjust(0.1),
        );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                card(p)
                    .child(card_header(label("Keyboard", "Tastatur"), None, p))
                    .child(self.choice(
                        "input.commandSends",
                        label("⌘ Command sends", "⌘ Command sendet"),
                        label("For Windows and Linux with the default key mapping.", "Für Windows und Linux mit Standardbelegung."),
                        &[("super", "Super / Win"), ("ctrl", label("Ctrl", "Strg"))],
                        p,
                        cx,
                    ))
                    .child(self.choice(
                        "input.controlSends",
                        label("⌃ Control sends", "⌃ Control sendet"),
                        label("For Windows and Linux with the default key mapping.", "Für Windows und Linux mit Standardbelegung."),
                        &[("ctrl", label("Ctrl", "Strg")), ("super", "Super / Win")],
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "input.systemShortcuts",
                        label("Send system shortcuts to the computer", "Systemkurzbefehle an den Computer senden"),
                        label("In full screen, send ⌘Tab, ⌘Space, ⌘Q and ⌘` to the computer. Requires macOS Accessibility permission.", "Im Vollbild gehen ⌘Tab, ⌘Leertaste, ⌘Q und ⌘` an den Computer. Erfordert die macOS-Freigabe für Bedienungshilfen."),
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "input.rightCommandAltGr",
                        label("Use right Command as AltGr", "Rechte Command-Taste als AltGr"),
                        label("Allows combinations such as AltGr+Q on German PC keyboards.", "Ermöglicht beispielsweise AltGr+Q auf deutschen PC-Tastaturen."),
                        p,
                        cx,
                    )),
            )
            .child(
                card(p)
                    .child(card_header(label("Mouse and trackpad", "Maus und Trackpad"), None, p))
                    .child(self.flag(
                        "input.localPointer",
                        label("Draw the pointer locally", "Mauszeiger lokal zeichnen"),
                        label("Takes effect the next time you connect.", "Wird beim nächsten Verbindungsaufbau ausgehandelt."),
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "input.pointerCaptured",
                        label("Capture the mouse for relative movement", "Maus für relative Bewegungen einfangen"),
                        label("Click the picture to capture the mouse. Press Control and Option to release it.", "Klick ins Bild fängt die Maus ein. Control und Option geben sie frei."),
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "input.naturalScroll",
                        label("Natural scrolling", "Natürliche Scrollrichtung"),
                        label("Follow this Mac’s scroll direction.", "Folgt der Scrollrichtung dieses Macs."),
                        p,
                        cx,
                    ))
                    .child(setting_row(
                        label("Scroll speed", "Scrollgeschwindigkeit"),
                        label("Multiplier for the mouse wheel and trackpad.", "Multiplikator für Mausrad und Trackpad."),
                        speed_control.into_any_element(),
                        p,
                    ))
                    .child(self.flag(
                        "input.pinchZooms",
                        label("Pinch to zoom", "Mit zwei Fingern zoomen"),
                        label("Send the zoom gesture to the computer.", "Sendet die Zoomgeste an den Computer."),
                        p,
                        cx,
                    )),
            )
    }

    fn sharing(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                card(p)
                    .child(card_header(label("Sound and sharing", "Ton und Freigaben"), None, p))
                    .child(self.flag(
                        "sound.default",
                        label("Play sound on this Mac", "Ton am Mac wiedergeben"),
                        label("Default for computers without a sound preference.", "Standard für Computer ohne eigene Tonauswahl."),
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "clipboard.default",
                        label("Share the clipboard", "Zwischenablage teilen"),
                        label("Default for computers without a clipboard preference.", "Standard für Computer ohne eigene Auswahl zur Zwischenablage."),
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "media.remember",
                        label("Remember microphone and camera", "Mikrofon und Kamera merken"),
                        label("Reconnect previously allowed devices as in the last session.", "Bereits erlaubte Geräte werden wie in der letzten Sitzung zugeschaltet."),
                        p,
                        cx,
                    )),
            )
            .child(card(p).child(card_header(
                label("Received files", "Empfangene Dateien"),
                Some(&self.data.folder),
                p,
            )))
            .child(
                card(p)
                    .child(card_header(label("Security", "Sicherheit"), None, p))
                    .child(self.flag(
                        "security.requireAuth",
                        label("Authenticate locally before connecting", "Vor dem Verbinden lokal authentifizieren"),
                        label("Use Touch ID or the Mac password. Can be changed for each computer.", "Verwendet Touch ID oder das Mac-Passwort. Pro Computer anpassbar."),
                        p,
                        cx,
                    )),
            )
    }

    fn profile_choices(&self, computer: Option<&Computer>, p: &Palette, cx: &Context<Self>) -> Div {
        let (key, choices, current) = match computer {
            Some(c) => ("quality", COMPUTER_PROFILES, c.quality.as_str()),
            None => (PROFILE, GLOBAL_PROFILES, self.value(PROFILE)),
        };
        let mut buttons = div().flex().flex_wrap().gap_1();
        for &(value, english, german) in choices {
            let id = computer.map(|c| c.id.clone());
            buttons = buttons.child(clickable_btn(
                format!("{key}-{value}"),
                label(english, german),
                if current == value {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                },
                true,
                p,
                cx.listener(move |s, _, _, cx| s.set(id.as_deref(), key, value, cx)),
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .py_2()
            .child(if computer.is_some() {
                label("Picture profile for this computer", "Bildprofil dieses Computers")
            } else {
                label("Default picture profile", "Standard-Bildprofil")
            })
            .child(label("Changing the profile reconnects the active session.", "Ein Profilwechsel verbindet die aktive Sitzung neu."))
            .child(buttons)
    }

    fn host_choices<'a>(
        &self,
        c: &Computer,
        key: &'static str,
        title: &str,
        current: &str,
        options: impl IntoIterator<Item = (&'a str, &'a str)>,
        p: &Palette,
        cx: &Context<Self>,
    ) -> Div {
        let mut buttons = div().flex().flex_wrap().gap_1();
        for (value, label) in options {
            let selected = value == current;
            let value = value.to_owned();
            let id = c.id.clone();
            buttons = buttons.child(clickable_btn(
                format!("{key}-{value}"),
                label,
                if selected {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                },
                true,
                p,
                cx.listener(move |s, _, _, cx| s.set(Some(&id), key, &value, cx)),
            ));
        }
        div()
            .flex()
            .flex_col()
            .py_2()
            .gap_2()
            .child(title.to_owned())
            .child(buttons)
    }

    fn computers(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col().gap_1();
        for c in &self.data.computers {
            let id = c.id.clone();
            let selected = Some(&id) == self.computer.as_ref();
            let label = format!("{} · {}", c.name, c.address);
            list = list.child(clickable_btn(
                id.clone(),
                &label,
                if selected {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                },
                true,
                p,
                cx.listener(move |s, _, _, cx| {
                    s.computer = Some(id.clone());
                    cx.notify();
                }),
            ));
        }
        let Some(c) = self
            .data
            .computers
            .iter()
            .find(|c| Some(&c.id) == self.computer.as_ref())
        else {
            return card(p)
                .child(card_header(label("Saved computers", "Gespeicherte Computer"), None, p))
                .child(label("Add computers from the Computers page.", "Computer lassen sich in der Übersicht „Computer“ hinzufügen."));
        };
        let mut displays = vec![("", label("Current window", "Aktuelles Fenster"))];
        displays.extend(
            self.data
                .screens
                .iter()
                .map(|name| (name.as_str(), name.as_str())),
        );
        if !c.screen.is_empty() && !self.data.screens.contains(&c.screen) {
            displays.push((&c.screen, &c.screen));
        }
        let host_flag = |key: &'static str, on: bool, enabled: bool| {
            let id = c.id.clone();
            toggle_switch(
                key,
                on,
                enabled,
                p,
                cx.listener(move |s: &mut Self, _, _, cx| {
                    s.set(Some(&id), key, if on { "false" } else { "true" }, cx);
                }),
            )
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                card(p)
                    .child(card_header(label("Saved computers", "Gespeicherte Computer"), None, p))
                    .child(list),
            )
            .child(
                card(p)
                    .child(card_header(&c.name, Some(&c.address), p))
                    .child(self.profile_choices(Some(c), p, cx))
                    .child(self.host_choices(
                        c,
                        "auth",
                        label("Local authentication", "Lokale Authentifizierung"),
                        &c.authentication,
                        [("", label("Default", "Standard")), ("always", label("Always", "Immer")), ("never", label("Never", "Nie"))],
                        p,
                        cx,
                    ))
                    .child(setting_row(
                        label("Only join an existing session", "Nur an laufende Sitzung anschließen"),
                        label("Requires host support.", "Erfordert Unterstützung durch den Host."),
                        host_flag("attach", c.attach_only, true),
                        p,
                    ))
                    .child(setting_row(
                        label("Wake before connecting", "Vor dem Verbinden aufwecken"),
                        if c.can_wake {
                            label("Send a Wake-on-LAN packet.", "Sendet ein Wake-on-LAN-Paket.")
                        } else {
                            label("Requires a saved network adapter address.", "Dafür muss eine Netzwerkadresse der Netzwerkkarte gespeichert sein.")
                        },
                        host_flag("wake", c.wake, c.can_wake),
                        p,
                    )),
            )
            .child({
                let mut display = card(p).child(card_header(label("Display", "Anzeige"), None, p));
                for (key, title, value) in [
                    ("placement", label("Host display", "Bildschirm am Host"), c.placement.clone()),
                    ("size", label("Picture size", "Bildgröße"), c.size.to_string()),
                    ("side", label("Second display position", "Position des Zweitdisplays"), c.side.to_string()),
                    ("bitrate", label("Bitrate limit", "Bitratenlimit"), c.bitrate.to_string()),
                ] {
                    let choices = crate::mac::preferences::computer_choices(key);
                    display = display.child(self.host_choices(
                        c,
                        key,
                        title,
                        &value,
                        choices.iter().map(|&(value, en, de)| (value, label(en, de))),
                        p,
                        cx,
                    ));
                }
                display.child(self.host_choices(
                    c,
                    "screen",
                    label("Display on this Mac", "Anzeige auf dem Mac"),
                    &c.screen,
                    displays,
                    p,
                    cx,
                ))
            })
            .child(
                card(p)
                    .child(card_header(label("Sound and sharing", "Ton und Freigaben"), None, p))
                    .child(setting_row(
                        label("Play sound on this Mac", "Ton am Mac wiedergeben"),
                        label("When the session starts.", "Beim Sitzungsstart."),
                        host_flag("sound", c.sound, true),
                        p,
                    ))
                    .child(setting_row(
                        label("Share the clipboard", "Zwischenablage teilen"),
                        label("When the session starts, if the computer allows it.", "Beim Sitzungsstart, sofern der Computer dies erlaubt."),
                        host_flag("clipboard", c.clipboard, true),
                        p,
                    )),
            )
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.revision != unsafe { rm_settings_revision() } { self.reload(); }
        // The page sits in the launcher, beside its sidebar: it takes the launcher's look.
        let p = self
            .viewer
            .upgrade()
            .map(|v| v.read(cx).palette)
            .unwrap_or_else(|| solid_palette(window));
        let mut tabs = div().flex().flex_wrap().gap_2();
        for (tab, label) in [
            (Tab::Session, label("Session & video", "Sitzung & Bild")),
            (Tab::Input, label("Input", "Eingabe")),
            (Tab::Sharing, label("Sharing", "Freigaben")),
            (Tab::Computers, label("Computers", "Computer")),
        ] {
            tabs = tabs.child(clickable_btn(
                label,
                label,
                if self.tab == tab {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                },
                true,
                &p,
                cx.listener(move |s, _, _, cx| {
                    s.tab = tab;
                    cx.notify();
                }),
            ));
        }
        let body = match self.tab {
            Tab::Session => self.session(&p, cx),
            Tab::Input => self.input(&p, cx),
            Tab::Sharing => self.sharing(&p, cx),
            Tab::Computers => self.computers(&p, cx),
        };
        let error = self.error.as_ref().or(self.data.error.as_ref());
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.main_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .key_context("RemotemanSettings")
            .on_action(cx.listener(|s, _: &CloseSettings, window, cx| s.close(window, cx)))
            .child(
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(clickable_btn(
                                "settings-back",
                                label("Back", "Zurück"),
                                BtnKind::Secondary,
                                true,
                                &p,
                                cx.listener(|s, _, window, cx| s.close(window, cx)),
                            ))
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(label("Mac settings", "Mac-Einstellungen")),
                            ),
                    )
                    .child(tabs),
            )
            .when_some(error, |d, e| {
                d.child(div().px_4().text_sm().text_color(p.red).child(e.clone()))
            })
            .child(
                div()
                    .id(("settings-page", self.tab as usize))
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .px_4()
                    .pb_4()
                    .child(body),
            )
    }
}
