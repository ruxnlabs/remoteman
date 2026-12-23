//! Shared WAN relay settings section, pair-dialog host key input, and per-computer relay/key
//! controls for `remoteman-viewer-app` (shared by Linux, Windows, and macOS viewers).

use gpui::{AnyElement, AppContext, ClickEvent, Context, Entity, IntoElement, ParentElement, Styled, div, px};
use remoteman_ui::Palette;
use remoteman_ui::app_window::{button, caption, row, section};
use remoteman_ui::components::BtnKind;
use remoteman_ui::text_input;
use serde_json::{Value, json};

use crate::view::{J, Viewer, cmd, label};

pub struct RelayInputs {
    pub addr: Entity<text_input::TextInput>,
    pub tls_addr: Entity<text_input::TextInput>,
    pub tls_cert_fp: Entity<text_input::TextInput>,
    pub token: Entity<text_input::TextInput>,
    pub pair_fp: Entity<text_input::TextInput>,
    pub computer_addr: Entity<text_input::TextInput>,
    loaded_global: bool,
    loaded_for: String,
}

impl RelayInputs {
    pub fn new(cx: &mut Context<Viewer>) -> Self {
        let field = |cx: &mut Context<Viewer>, ph: &'static str| {
            cx.new(|cx| text_input::TextInput::new(ph, cx))
        };
        Self {
            addr: field(cx, "relay.example.com:3478 or tls://..."),
            tls_addr: field(cx, "relay.example.com:443 (optional)"),
            tls_cert_fp: field(cx, "64-hex SHA-256 pin (optional)"),
            token: field(cx, "Shared secret or rmt1 bearer token (optional)"),
            pair_fp: field(cx, "64-hex host key (optional, for WAN)"),
            computer_addr: field(cx, "Override relay address (blank = global)"),
            loaded_global: false,
            loaded_for: String::new(),
        }
    }

    pub fn sync_global(&mut self, state: &Value, cx: &mut Context<Viewer>) {
        if self.loaded_global {
            return;
        }
        let r = state.o("settings").o("relay");
        if !r.is_object() {
            return;
        }
        self.loaded_global = true;
        self.addr.update(cx, |t, cx| t.set_text(r.s("addr"), cx));
        self.tls_addr.update(cx, |t, cx| t.set_text(r.s("tls_addr"), cx));
        self.tls_cert_fp.update(cx, |t, cx| t.set_text(r.s("tls_cert_fp"), cx));
        self.token.update(cx, |t, cx| t.set_text(r.s("token"), cx));
    }

    pub fn sync_computer(&mut self, address: &str, c: &Value, cx: &mut Context<Viewer>) {
        if self.loaded_for == address {
            return;
        }
        self.loaded_for = address.to_owned();
        let val = c.o("relay").s("addr");
        self.computer_addr.update(cx, |t, cx| t.set_text(val, cx));
    }

    pub fn clear_pair_fp(&mut self, cx: &mut Context<Viewer>) {
        self.pair_fp.update(cx, |t, cx| t.set_text("", cx));
    }

    pub fn global_payload(&self, cx: &Context<Viewer>) -> Value {
        json!({
            "addr": self.addr.read(cx).text().trim(),
            "tls_addr": opt_text(self.tls_addr.read(cx).text()),
            "tls_cert_fp": opt_text(self.tls_cert_fp.read(cx).text()),
            "token": opt_text(self.token.read(cx).text()),
        })
    }

    pub fn clear_global(&mut self, cx: &mut Context<Viewer>) -> Value {
        self.addr.update(cx, |t, cx| t.set_text("", cx));
        self.tls_addr.update(cx, |t, cx| t.set_text("", cx));
        self.tls_cert_fp.update(cx, |t, cx| t.set_text("", cx));
        self.token.update(cx, |t, cx| t.set_text("", cx));
        json!({ "addr": "", "tls_addr": Value::Null, "tls_cert_fp": Value::Null, "token": Value::Null })
    }
}

fn opt_text(s: &str) -> Value {
    let t = s.trim();
    if t.is_empty() { Value::Null } else { Value::String(t.to_owned()) }
}

/// Optional `"WAN Relay"` settings section. Shown only when the platform exposes `settings.relay`.
pub fn settings_section(v: &mut Viewer, cx: &mut Context<Viewer>, p: &Palette) -> Option<AnyElement> {
    if !v.state.o("settings").o("relay").is_object() {
        return None;
    }
    v.relay.sync_global(&v.state.clone(), cx);
    let save = button(
        "relay-save",
        label("Save", "Speichern"),
        BtnKind::Primary,
        true,
        p,
        cx.listener(|v, _: &ClickEvent, window, cx| {
            let payload = v.relay.global_payload(cx);
            let command = cmd("set-relay", payload);
            v.command(&command, window, cx);
        }),
    );
    let clear = button(
        "relay-clear",
        label("Clear", "Löschen"),
        BtnKind::Secondary,
        true,
        p,
        cx.listener(|v, _: &ClickEvent, window, cx| {
            let payload = v.relay.clear_global(cx);
            let command = cmd("set-relay", payload);
            v.command(&command, window, cx);
        }),
    );
    let body = vec![
        div().w_full().py(px(4.0)).child(text_input::field(&v.relay.addr, label("Relay address (UDP host:port or tls://host:port)", "Relay-Adresse (UDP host:port oder tls://host:port)"), p, cx)).into_any_element(),
        div().w_full().py(px(4.0)).child(text_input::field(&v.relay.tls_addr, label("TLS/TCP 443 fallback (optional)", "TLS/TCP-443-Fallback (optional)"), p, cx)).into_any_element(),
        div().w_full().py(px(4.0)).child(text_input::field(&v.relay.tls_cert_fp, label("TLS certificate SHA-256 fingerprint (optional)", "TLS-Zertifikat-Fingerabdruck (optional)"), p, cx)).into_any_element(),
        div().w_full().py(px(4.0)).child(text_input::field(&v.relay.token, label("Relay token (optional)", "Relay-Token (optional)"), p, cx)).into_any_element(),
        div().w_full().flex().items_center().justify_between().pt(px(6.0)).child(caption(label("Direct LAN is always tried first; relay is used automatically when unreachable.", "Direktes LAN wird immer zuerst versucht; der Relay greift automatisch."), p)).child(div().flex().gap(px(8.0)).child(clear).child(save)).into_any_element(),
    ];
    Some(section(Some(label("WAN Relay", "WAN-Relay")), body, p))
}

/// Optional per-computer relay override row for the computer's Connection section.
pub fn computer_relay_row(v: &mut Viewer, address: &str, c: &Value, cx: &mut Context<Viewer>, p: &Palette) -> Option<AnyElement> {
    if !c.o("relay").is_object() {
        return None;
    }
    v.relay.sync_computer(address, c, cx);
    let addr_owned = address.to_owned();
    let save = button(
        "c-relay-save",
        label("Save", "Speichern"),
        BtnKind::Secondary,
        true,
        p,
        cx.listener(move |v, _: &ClickEvent, window, cx| {
            let command = cmd("set-computer-relay", json!({
                "address": addr_owned,
                "addr": v.relay.computer_addr.read(cx).text().trim(),
            }));
            v.command(&command, window, cx);
        }),
    );
    let right = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(div().w(px(210.0)).child(text_input::field(&v.relay.computer_addr, label("Global relay", "Globaler Relay"), p, cx)))
        .child(save)
        .into_any_element();
    Some(row(
        label("WAN relay override", "WAN-Relay-Überschreibung"),
        Some(label("Leave blank to use the global WAN relay setting", "Leer lassen, um die globale Einstellung zu verwenden")),
        Some(right),
        false,
        p,
    ))
}

/// Optional `"Copy full key"` button for a paired computer's Pairing section.
pub fn copy_full_key_button(c: &Value, p: &Palette) -> Option<AnyElement> {
    let full = c.s("full_key").to_owned();
    if full.is_empty() {
        return None;
    }
    Some(button("copy-full-key", label("Copy full key", "Vollständigen Schlüssel kopieren"), BtnKind::Secondary, true, p, move |_, _, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(full.clone()));
    }))
}
