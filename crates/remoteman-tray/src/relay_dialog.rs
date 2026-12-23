//! WAN relay configuration dialog for Linux `remoteman-tray` (using `remoteman_ui::text_input`).

use gpui::{AnyElement, App, AppContext, ClickEvent, Context, Entity, IntoElement, Window};
use remoteman_host_ui as shared;
use remoteman_ui::app_window as ui;
use remoteman_ui::components::BtnKind;
use remoteman_ui::{Palette, text_input};
use serde_json::json;

use crate::core::Action;
use crate::host::RelayInfo;
use crate::window::HostWindow;

pub struct RelayDialog {
    pub open: bool,
    pub addr: Entity<text_input::TextInput>,
    pub tls_addr: Entity<text_input::TextInput>,
    pub tls_cert_fp: Entity<text_input::TextInput>,
    pub token: Entity<text_input::TextInput>,
}

impl RelayDialog {
    pub fn new(cx: &mut Context<HostWindow>) -> Self {
        let field = |cx: &mut Context<HostWindow>, placeholder: &'static str| {
            cx.new(|cx| text_input::TextInput::new(placeholder, cx))
        };
        Self {
            open: false,
            addr: field(cx, "relay.example.com:3478 or tls://..."),
            tls_addr: field(cx, "relay.example.com:443 (optional)"),
            tls_cert_fp: field(cx, "64-hex SHA-256 pin (optional)"),
            token: field(cx, "Shared secret or rmt1 bearer token (optional)"),
        }
    }

    pub fn open_with(&mut self, info: &RelayInfo, window: &mut Window, cx: &mut App) {
        self.addr.update(cx, |t, cx| t.set_text(&info.addr, cx));
        self.tls_addr.update(cx, |t, cx| t.set_text(&info.tls_addr, cx));
        self.tls_cert_fp.update(cx, |t, cx| t.set_text(&info.tls_cert_fp, cx));
        self.token.update(cx, |t, cx| t.set_text("", cx));
        self.open = true;
        window.refresh();
    }

    pub fn save_command(&self, cx: &Context<HostWindow>) -> String {
        let payload = json!({
            "addr": self.addr.read(cx).text().trim(),
            "tls_addr": opt_text(self.tls_addr.read(cx).text()),
            "tls_cert_fp": opt_text(self.tls_cert_fp.read(cx).text()),
            "token": opt_text(self.token.read(cx).text()),
        });
        format!("set relay {payload}")
    }

    pub fn draw(&self, p: &Palette, cx: &mut Context<HostWindow>) -> AnyElement {
        let body: Vec<AnyElement> = vec![
            shared::dialog_words("Configure a self-hosted remoteman-relay so paired devices can connect from outside your network. Direct LAN is always tried first.", p),
            text_input::field(&self.addr, "Relay address (UDP host:port or tls://host:port)", p, cx).into_any_element(),
            text_input::field(&self.tls_addr, "TLS/TCP 443 fallback (optional)", p, cx).into_any_element(),
            text_input::field(&self.tls_cert_fp, "TLS certificate SHA-256 fingerprint (optional)", p, cx).into_any_element(),
            text_input::field(&self.token, "Relay token (leave blank to omit)", p, cx).into_any_element(),
        ];
        let cancel = ui::button("relay-cancel", "Cancel", BtnKind::Secondary, true, p, cx.listener(|v: &mut HostWindow, _: &ClickEvent, window, cx| {
            v.close_relay_dialog(window, cx);
        }));
        let save = ui::button("relay-save", "Save", BtnKind::Primary, true, p, cx.listener(|v: &mut HostWindow, _: &ClickEvent, window, cx| {
            v.save_relay_dialog(window, cx);
        }));
        ui::dialog("WAN relay settings", body, vec![cancel, save], p)
    }
}

fn opt_text(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

pub fn copy_to_clipboard(text: &str, cx: &mut App) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()));
}

pub fn clear_action() -> Action {
    Action::Tell("clear relay".into())
}
