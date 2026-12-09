// The GPUI controls edit the values used by the native session and input code.
use crate::mac::take;
use gpui::{
    App, Bounds, Context, Div, FocusHandle, FontWeight, KeyBinding, TitlebarOptions, Window,
    WindowBounds, WindowOptions, actions, div, prelude::*, px, size,
};
use remoteman_ui::{
    AccentColor, BackdropMode, CustomThemeColors, Palette, ThemeFlavor,
    components::{BtnKind, card, card_header, clickable_btn, setting_row, stepper, toggle_switch},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    ffi::{CString, c_char},
};

unsafe extern "C" {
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
    cx.on_action(|_: &OpenSettings, cx| cx.defer(|cx| open(Destination::Current, cx)));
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

pub(super) fn open(destination: Destination, cx: &mut App) {
    if let Some(window) = cx.windows().iter().find_map(|w| w.downcast::<Settings>()) {
        let _ = window.update(cx, |s, w, cx| {
            s.show(destination);
            w.activate_window();
            cx.notify();
        });
        return;
    }
    let screen = cx
        .primary_display()
        .map(|d| d.bounds().size)
        .unwrap_or(size(px(820.), px(750.)));
    let bounds = Bounds::centered(
        None,
        size(
            px(780.).min(screen.width - px(36.)),
            px(680.).min(screen.height - px(80.)),
        ),
        cx,
    );
    let result = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(560.), px(390.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Einstellungen".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                focus.focus(window);
                let mut settings = Settings {
                    tab: Tab::Session,
                    data: Snapshot::default(),
                    computer: None,
                    error: None,
                    focus,
                };
                settings.show(destination);
                cx.observe_window_activation(window, |s: &mut Settings, window, cx| {
                    if window.is_window_active() {
                        s.reload();
                        cx.notify();
                    }
                })
                .detach();
                settings
            })
        },
    );
    if let Err(error) = result {
        eprintln!("Einstellungsfenster: {error}");
    }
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

struct Settings {
    tab: Tab,
    data: Snapshot,
    computer: Option<String>,
    error: Option<String>,
    focus: FocusHandle,
}

pub(super) const PROFILE: &str = "gpui.pictureProfile";
pub(super) const COMPUTER_PROFILES: &[(&str, &str)] = &[
    ("default", "Globale Vorgabe"),
    ("desktop", "Desktop & Code"),
    ("latency", "Geringe Latenz"),
    ("balanced", "Ausgewogen"),
    ("best", "Beste Bildqualität"),
    ("games", "Spiele"),
];
pub(super) const GLOBAL_PROFILES: &[(&str, &str)] = COMPUTER_PROFILES.split_at(1).1;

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
    fn show(&mut self, destination: Destination) {
        if let Destination::Computer(id) = destination {
            self.tab = Tab::Computers;
            self.computer = Some(id);
        }
        self.reload();
    }

    fn reload(&mut self) {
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
            self.error = Some("Einstellungen konnten nicht gelesen werden.".into());
        }
    }

    fn set(&mut self, computer: Option<&str>, key: &str, value: &str, cx: &mut Context<Self>) {
        self.error = store(computer, key, value);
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
                    .child(card_header("Sitzungsfenster", None, p))
                    .child(self.flag(
                        "gpui.startFullscreen",
                        "Im Vollbild starten",
                        "Öffnet neue Sitzungen im Vollbild.",
                        p,
                        cx,
                    ))
                    .child(self.choice(
                        "windowControls",
                        "Bedienelemente im Fenster",
                        "Im Vollbild erscheint die Leiste am oberen Bildrand.",
                        &[("slideIn", "Bei Hover"), ("titleBar", "Immer sichtbar")],
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "gpui.previewOnDisconnect",
                        "Vorschaubild beim Trennen speichern",
                        "Verwendet das letzte Videobild für die Rechnerkarte.",
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "showFiguresAtStart",
                        "Statistik beim Verbinden anzeigen",
                        "Zeigt die Sitzungswerte über dem Bild.",
                        p,
                        cx,
                    )),
            )
            .child(
                card(p)
                    .child(card_header("Bildübertragung", None, p))
                    .child(self.profile_choices(None, p, cx))
                    .child(self.flag(
                        "picture.fullRefresh",
                        "Bildwiederholrate des Monitors anfordern",
                        "Ausgeschaltet wird die Anforderung auf 60 Hz begrenzt.",
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "picture.hdr",
                        "HDR anfordern",
                        "Für Rechner und Bildschirme, die HDR unterstützen.",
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
                    .child(card_header("Tastatur", None, p))
                    .child(self.choice(
                        "input.commandSends",
                        "⌘ Command sendet",
                        "Für Windows und Linux mit Standardbelegung.",
                        &[("super", "Super / Win"), ("ctrl", "Strg")],
                        p,
                        cx,
                    ))
                    .child(self.choice(
                        "input.controlSends",
                        "⌃ Control sendet",
                        "Für Windows und Linux mit Standardbelegung.",
                        &[("ctrl", "Strg"), ("super", "Super / Win")],
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "input.systemShortcuts",
                        "Systemkurzbefehle an den Rechner senden",
                        "Im Vollbild gehen ⌘Tab, ⌘Leertaste, ⌘Q und ⌘` an den Rechner. Erfordert die macOS-Freigabe für Bedienungshilfen.",
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "input.rightCommandAltGr",
                        "Rechte Command-Taste als AltGr",
                        "Ermöglicht beispielsweise AltGr+Q auf deutschen PC-Tastaturen.",
                        p,
                        cx,
                    )),
            )
            .child(
                card(p)
                    .child(card_header("Maus und Trackpad", None, p))
                    .child(self.flag(
                        "input.localPointer",
                        "Mauszeiger lokal zeichnen",
                        "Wird beim nächsten Verbindungsaufbau ausgehandelt.",
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "input.pointerCaptured",
                        "Maus für relative Bewegungen einfangen",
                        "Klick ins Bild fängt die Maus ein. Control und Option geben sie frei.",
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "input.naturalScroll",
                        "Natürliche Scrollrichtung",
                        "Folgt der Scrollrichtung dieses Macs.",
                        p,
                        cx,
                    ))
                    .child(setting_row(
                        "Scrollgeschwindigkeit",
                        "Multiplikator für Mausrad und Trackpad.",
                        speed_control.into_any_element(),
                        p,
                    ))
                    .child(self.flag(
                        "input.pinchZooms",
                        "Mit zwei Fingern zoomen",
                        "Sendet die Zoomgeste an den entfernten Rechner.",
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
                    .child(card_header("Ton und Freigaben", None, p))
                    .child(self.flag(
                        "sound.default",
                        "Ton am Mac wiedergeben",
                        "Standard für Rechner ohne eigene Tonauswahl.",
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "clipboard.default",
                        "Zwischenablage teilen",
                        "Standard für Rechner ohne eigene Auswahl zur Zwischenablage.",
                        p,
                        cx,
                    ))
                    .child(self.flag(
                        "media.remember",
                        "Mikrofon und Kamera merken",
                        "Bereits erlaubte Geräte werden wie in der letzten Sitzung zugeschaltet.",
                        p,
                        cx,
                    )),
            )
            .child(card(p).child(card_header(
                "Empfangene Dateien",
                Some(&self.data.folder),
                p,
            )))
            .child(
                card(p)
                    .child(card_header("Sicherheit", None, p))
                    .child(self.flag(
                        "security.requireAuth",
                        "Vor dem Verbinden lokal authentifizieren",
                        "Verwendet Touch ID oder das Mac-Passwort. Pro Rechner anpassbar.",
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
        for &(value, label) in choices {
            let id = computer.map(|c| c.id.clone());
            buttons = buttons.child(clickable_btn(
                format!("{key}-{value}"),
                label,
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
                "Bildprofil dieses Rechners"
            } else {
                "Standard-Bildprofil"
            })
            .child("Ein Profilwechsel verbindet die aktive Sitzung neu.")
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
                .child(card_header("Gespeicherte Rechner", None, p))
                .child("Rechner lassen sich im Hauptfenster hinzufügen.");
        };
        let mut displays = vec![("", "Aktuelles Fenster")];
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
                    .child(card_header("Gespeicherte Rechner", None, p))
                    .child(list),
            )
            .child(
                card(p)
                    .child(card_header(&c.name, Some(&c.address), p))
                    .child(self.profile_choices(Some(c), p, cx))
                    .child(self.host_choices(
                        c,
                        "auth",
                        "Lokale Authentifizierung",
                        &c.authentication,
                        [("", "Standard"), ("always", "Immer"), ("never", "Nie")],
                        p,
                        cx,
                    ))
                    .child(setting_row(
                        "Nur an laufende Sitzung anschließen",
                        "Erfordert Unterstützung durch den Host.",
                        host_flag("attach", c.attach_only, true),
                        p,
                    ))
                    .child(setting_row(
                        "Vor dem Verbinden aufwecken",
                        if c.can_wake {
                            "Sendet ein Wake-on-LAN-Paket."
                        } else {
                            "Dafür muss eine Netzwerkadresse der Netzwerkkarte gespeichert sein."
                        },
                        host_flag("wake", c.wake, c.can_wake),
                        p,
                    )),
            )
            .child({
                let mut display = card(p).child(card_header("Anzeige", None, p));
                for (key, title, value) in [
                    ("placement", "Bildschirm am Host", c.placement.clone()),
                    ("size", "Bildgröße", c.size.to_string()),
                    ("side", "Position des Zweitdisplays", c.side.to_string()),
                    ("bitrate", "Bitratenlimit", c.bitrate.to_string()),
                ] {
                    let choices = crate::mac::preferences::computer_choices(key);
                    display = display.child(self.host_choices(
                        c,
                        key,
                        title,
                        &value,
                        choices.iter().copied(),
                        p,
                        cx,
                    ));
                }
                display.child(self.host_choices(
                    c,
                    "screen",
                    "Anzeige auf dem Mac",
                    &c.screen,
                    displays,
                    p,
                    cx,
                ))
            })
            .child(
                card(p)
                    .child(card_header("Ton und Freigaben", None, p))
                    .child(setting_row(
                        "Ton am Mac wiedergeben",
                        "Beim Sitzungsstart.",
                        host_flag("sound", c.sound, true),
                        p,
                    ))
                    .child(setting_row(
                        "Zwischenablage teilen",
                        "Beim Sitzungsstart, sofern der Rechner dies erlaubt.",
                        host_flag("clipboard", c.clipboard, true),
                        p,
                    )),
            )
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::build(
            ThemeFlavor::System,
            AccentColor::Blue,
            BackdropMode::Solid,
            &CustomThemeColors::default(),
            window.appearance(),
        );
        let mut tabs = div().flex().gap_2();
        for (tab, label) in [
            (Tab::Session, "Sitzung & Bild"),
            (Tab::Input, "Eingabe"),
            (Tab::Sharing, "Freigaben"),
            (Tab::Computers, "Rechner"),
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
            .on_action(|_: &CloseSettings, w, _| w.remove_window())
            .child(
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Einstellungen"),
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
