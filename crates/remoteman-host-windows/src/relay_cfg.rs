//! Self-hosted WAN relay configuration persistence and control-pipe helpers for the Windows host.

use std::path::Path;
use std::sync::{Mutex, OnceLock};

use remoteman_core::host::Host;
use remoteman_core::{RelayConfig, WanRelay};
use serde_json::{Value, json};

#[derive(Default)]
struct State {
    saved: RelayConfig,
    active: RelayConfig,
    cli_override: bool,
}

static RELAY: OnceLock<Mutex<State>> = OnceLock::new();

fn slot() -> &'static Mutex<State> {
    RELAY.get_or_init(|| Mutex::new(State::default()))
}

pub fn init(saved: RelayConfig, cli: Option<RelayConfig>) -> Option<WanRelay> {
    let saved = saved.normalized();
    let cli_override = cli.is_some();
    let active = cli.unwrap_or_else(|| saved.clone()).normalized();
    let resolved = match active.resolve() {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("WAN relay configuration could not be resolved (running LAN-only): {e:#}");
            None
        }
    };
    let mut g = slot().lock().unwrap();
    g.saved = saved;
    g.active = active;
    g.cli_override = cli_override;
    resolved
}

pub fn current_saved() -> RelayConfig {
    slot().lock().unwrap().saved.clone()
}

pub fn status_json(host: &Host) -> Value {
    let g = slot().lock().unwrap();
    let rs = host.relay_status();
    let restart_needed = !g.cli_override && g.saved != g.active;
    json!({
        "addr": g.saved.addr,
        "tls_addr": g.saved.tls_addr.clone().unwrap_or_default(),
        "tls_cert_fp": g.saved.tls_cert_fp.clone().unwrap_or_default(),
        "has_token": g.saved.token.is_some(),
        "state": rs.state,
        "observed": rs.observed,
        "error": rs.error,
        "client_path": host.client_connection_path().as_str(),
        "restart_needed": restart_needed,
    })
}

pub fn handle_control(state: &Path, allowed: &crate::control::Allowed, line: &str) -> Option<String> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("set relay ") {
        let cfg = match serde_json::from_str::<RelayConfig>(rest.trim()) {
            Ok(c) => c.normalized(),
            Err(e) => return Some(format!("invalid relay JSON: {e}\n")),
        };
        slot().lock().unwrap().saved = cfg;
        return Some(match crate::control::save_public(state, allowed) {
            Ok(()) => "ok\n".into(),
            Err(e) => format!("done, but it won't be remembered: {e}\n"),
        });
    }
    if trimmed == "clear relay" {
        slot().lock().unwrap().saved = RelayConfig::default();
        return Some(match crate::control::save_public(state, allowed) {
            Ok(()) => "ok\n".into(),
            Err(e) => format!("done, but it won't be remembered: {e}\n"),
        });
    }
    None
}
