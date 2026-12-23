//! Shared "WAN relay" card for Remoteman Host's Devices page.

use gpui::{AnyElement, IntoElement, ParentElement, Styled, div, px};
use remoteman_ui::Palette;
use remoteman_ui::app_window as ui;
use remoteman_ui::components::{BtnKind, pill_badge};

use crate::view::{Card, on};
use crate::{Act, Do, RelayDisplay};

pub fn draw(relay: &RelayDisplay, editable: bool, act: &Act, p: &Palette) -> Card {
    let mut c = Card::new(Some("WAN relay"));
    let (label, fg, bg) = match relay.state.as_str() {
        "connected" => ("Connected", p.green, p.green_bg),
        "connected_tls" => ("Connected (TLS)", p.green, p.green_bg),
        "connecting" => ("Connecting…", p.amber, p.amber_bg),
        "error" => ("Error", p.red, p.red_bg),
        _ => ("Off", p.muted, p.surface0),
    };
    let mut desc = if relay.addr.is_empty() && relay.tls_addr.is_empty() {
        "Connect from outside your network through a self-hosted remoteman-relay.".to_owned()
    } else {
        let mut parts = Vec::new();
        if !relay.addr.is_empty() {
            parts.push(relay.addr.clone());
        }
        if !relay.tls_addr.is_empty() {
            parts.push(format!("TLS fallback {}", relay.tls_addr));
        }
        if let Some(obs) = relay.observed.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("Seen as {obs}"));
        }
        if relay.has_token {
            parts.push("Token set".to_owned());
        }
        parts.join(" · ")
    };
    if let Some(err) = relay.error.as_deref().filter(|s| !s.is_empty()) {
        desc.push_str(&format!("\n{err}"));
    }
    if relay.restart_needed {
        desc.push_str("\nRestart the host to apply the new relay settings.");
    }
    let mut actions: Vec<AnyElement> = vec![pill_badge(label, fg, bg, true).into_any_element()];
    if editable {
        if !relay.addr.is_empty() || !relay.tls_addr.is_empty() {
            actions.push(ui::button("relay-clear", "Clear", BtnKind::Secondary, true, p, on(act, Do::ClearRelay)));
        }
        let btn_label = if relay.addr.is_empty() && relay.tls_addr.is_empty() { "Configure…" } else { "Edit…" };
        actions.push(ui::button("relay-edit", btn_label, BtnKind::Secondary, true, p, on(act, Do::EditRelay)));
    }
    c.row("Self-hosted relay", Some(&desc), Some(div().flex().items_center().gap(px(8.0)).children(actions).into_any_element()));
    c
}
