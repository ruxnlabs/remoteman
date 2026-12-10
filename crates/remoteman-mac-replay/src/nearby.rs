// The discovery browser lives as long as this child window. Adding a result only writes
// to the computer library; the owner keeps its current session, settings and dialogs.
use super::{machines_command, rm_attach_nearby_window};
use gpui::{
    App, Bounds, Context, FocusHandle, KeyBinding, TitlebarOptions, Window, WindowBounds,
    WindowHandle, WindowOptions, actions, div, prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remoteman_ui::components::{BtnKind, clickable_btn};
use remoteman_ui::{AccentColor, BackdropMode, Palette, ThemeFlavor};
use remoteman_viewer_app::{J, cmd, label, localized_format};
use serde_json::{Value, json};
use std::ffi::c_void;

actions!(remoteman_nearby, [OpenNearby, CloseNearby]);

pub(super) fn init(cx: &mut App) {
    cx.on_action(|_: &OpenNearby, cx| {
        cx.defer(|cx| {
            if let Some(owner) = crate::mac::launcher(cx) {
                let _ = owner.update(cx, |viewer, window, cx| {
                    unsafe { crate::mac::rm_show_launcher() };
                    viewer.command(&cmd("open-nearby", Value::Null), window, cx);
                });
            }
        });
    });
    cx.bind_keys([
        KeyBinding::new("cmd-w", CloseNearby, Some("RemotemanNearby")),
        KeyBinding::new("escape", CloseNearby, Some("RemotemanNearby")),
    ]);
}

pub(super) struct NearbyWindow {
    focus: FocusHandle,
    status: String,
    results: Vec<Value>,
    message: Option<String>,
}

impl NearbyWindow {
    pub(super) fn open(
        owner: &Window,
        owner_view: *mut c_void,
        cx: &mut App,
    ) -> gpui::Task<Result<WindowHandle<Self>, String>> {
        let display_id = owner.display(cx).map(|d| d.id());
        let bounds = Bounds::centered(display_id, size(px(440.), px(300.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id,
                titlebar: Some(TitlebarOptions {
                    title: Some(label("Nearby VMs", "VMs in der Nähe").into()),
                    appears_transparent: false,
                    ..Default::default()
                }),
                window_min_size: Some(size(px(340.), px(210.))),
                is_minimizable: false,
                ..Default::default()
            },
            move |window, cx| {
                if let Ok(handle) = window.window_handle()
                    && let RawWindowHandle::AppKit(raw) = handle.as_raw()
                {
                    unsafe { rm_attach_nearby_window(owner_view, raw.ns_view.as_ptr()) };
                }
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    focus.focus(window, cx);
                    let message = machines_command(&cmd("discover", Value::Null)).err();
                    cx.on_release(|_, _| {
                        let _ = machines_command(&cmd("stop-discovery", Value::Null));
                    })
                    .detach();
                    Self {
                        focus,
                        status: "starting".into(),
                        results: vec![],
                        message,
                    }
                })
            },
        );
        cx.spawn(async move |_| {
            opened.await.map_err(|e| localized_format!("Could not open the discovery window. {e}", "Das Suchfenster konnte nicht geöffnet werden. {e}"))
        })
    }

    pub(super) fn sync(&mut self, machines: &Value, cx: &mut Context<Self>) {
        let status = machines.s("discovery");
        let results = machines.a("nearby");
        if status != self.status || results != self.results {
            self.status = status.to_owned();
            self.results = results.to_vec();
            cx.notify();
        }
    }

    fn add(&mut self, address: &str, name: &str, cx: &mut Context<Self>) {
        let result = machines_command(&cmd("add-nearby", json!({"address":address,"name":name})));
        self.message = Some(match result {
            Ok(()) => {
                self.results.retain(|row| row.s("address") != address);
                localized_format!("Added “{name}”.", "„{name}“ wurde hinzugefügt.")
            }
            Err(error) => error,
        });
        cx.notify();
    }
}

impl Render for NearbyWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::build(
            ThemeFlavor::System,
            AccentColor::Blue,
            BackdropMode::Solid,
            &Default::default(),
            window.appearance(),
        );
        let title = label("Nearby VMs", "VMs in der Nähe");
        if window.window_title() != title { window.set_window_title(title); }
        let status = match self.status.as_str() {
            "denied" => {
                label("Allow Remoteman Viewer to access the local network in System Settings → Privacy & Security → Local Network.", "Erlaube Remoteman Viewer in den Systemeinstellungen unter „Datenschutz & Sicherheit“ → „Lokales Netzwerk“ den Zugriff.")
            }
            "unavailable" => label("Network discovery is currently unavailable.", "Die Netzwerksuche ist derzeit nicht verfügbar."),
            "searching" if self.results.is_empty() => {
                label("Searching. No other VMs found yet.", "Suche läuft. Bisher wurden keine weiteren VMs gefunden.")
            }
            "searching" => label("Searching the local network…", "Suche im lokalen Netzwerk läuft …"),
            _ => label("Starting network discovery…", "Netzwerksuche wird gestartet …"),
        };
        let mut content = div()
            .id("nearby-window")
            .key_context("RemotemanNearby")
            .track_focus(&self.focus)
            .on_action(|_: &CloseNearby, w, _| w.remove_window())
            .size_full()
            .flex()
            .flex_col()
            .p(px(16.))
            .gap(px(12.))
            .bg(p.main_bg)
            .font_family(".SystemUIFont")
            .text_color(p.text)
            .child(div().text_size(px(13.)).text_color(p.subtext).child(status));
        if matches!(self.status.as_str(), "unavailable" | "denied") {
            content = content.child(div().flex().child(clickable_btn(
                "nearby-retry",
                label("Search again", "Erneut suchen"),
                BtnKind::Secondary,
                true,
                &p,
                cx.listener(|view, _, _, cx| {
                    view.message = machines_command(&cmd("discover", Value::Null)).err();
                    cx.notify();
                }),
            )));
        }
        let rows = self.results.iter().map(|result| {
            let name = result.s("name").to_owned();
            let address = result.s("address").to_owned();
            let subtitle = [result.s("os_name"), &address]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            div()
                .w_full()
                .flex()
                .items_center()
                .p(px(10.))
                .gap(px(10.))
                .bg(p.card_bg)
                .border_1()
                .border_color(p.border)
                .rounded(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(div().truncate().text_size(px(14.)).child(name.clone()))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(p.subtext)
                                .child(subtitle),
                        ),
                )
                .child(clickable_btn(
                    format!("add-{address}"),
                    label("Add", "Hinzufügen"),
                    BtnKind::Secondary,
                    true,
                    &p,
                    cx.listener(move |view, _, _, cx| view.add(&address, &name, cx)),
                ))
        });
        content
            .child(
                div()
                    .id("nearby-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(div().flex().flex_col().gap(px(6.)).children(rows)),
            )
            .children(
                self.message
                    .as_ref()
                    .map(|m| div().text_size(px(12.)).child(m.clone())),
            )
    }
}
