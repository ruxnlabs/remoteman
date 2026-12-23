//! Self-hosted WAN relay configuration persistence and control-socket helpers for `remotemand`.

use std::path::Path;
use std::sync::{Mutex, OnceLock};

use remoteman_core::host::Host;
use remoteman_core::{RelayConfig, WanRelay};
use serde_json::{Value, json};

const FILE_NAME: &str = "relay.json";

#[derive(Default)]
struct State {
    state_dir: Option<std::path::PathBuf>,
    saved: RelayConfig,
    active: RelayConfig,
    cli_override: bool,
}

static RELAY: OnceLock<Mutex<State>> = OnceLock::new();

fn slot() -> &'static Mutex<State> {
    RELAY.get_or_init(|| Mutex::new(State::default()))
}

pub fn load(state: &Path) -> RelayConfig {
    let Ok(text) = std::fs::read_to_string(state.join(FILE_NAME)) else {
        return RelayConfig::default();
    };
    serde_json::from_str::<RelayConfig>(&text)
        .map(RelayConfig::normalized)
        .unwrap_or_default()
}

pub fn save(state: &Path, cfg: &RelayConfig) -> std::io::Result<()> {
    std::fs::create_dir_all(state)?;
    let path = state.join(FILE_NAME);
    let data = serde_json::to_vec_pretty(&cfg.clone().normalized())
        .map_err(std::io::Error::other)?;
    std::fs::write(path, data)
}

/// Initialize relay state on daemon startup and resolve the effective `Option<WanRelay>`.
/// Resolution failures are logged and fall back to LAN-only so local access keeps working.
pub fn init(state: &Path, cli: Option<RelayConfig>) -> Option<WanRelay> {
    let saved = load(state);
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
    g.state_dir = Some(state.to_path_buf());
    g.saved = saved;
    g.active = active;
    g.cli_override = cli_override;
    resolved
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

pub fn handle_set(state: Option<&Path>, raw_json: &str) -> String {
    let Some(state) = state else {
        return "daemon has no state folder\n".into();
    };
    let cfg = match serde_json::from_str::<RelayConfig>(raw_json.trim()) {
        Ok(c) => c.normalized(),
        Err(e) => return format!("invalid relay JSON: {e}\n"),
    };
    if let Err(e) = save(state, &cfg) {
        return format!("couldn't save relay settings: {e}\n");
    }
    slot().lock().unwrap().saved = cfg;
    "ok\n".into()
}

pub fn handle_clear(state: Option<&Path>) -> String {
    let Some(state) = state else {
        return "daemon has no state folder\n".into();
    };
    let empty = RelayConfig::default();
    if let Err(e) = save(state, &empty) {
        return format!("couldn't clear relay settings: {e}\n");
    }
    slot().lock().unwrap().saved = empty;
    "ok\n".into()
}

pub fn handle_control(words: &str, allowed: bool) -> Option<String> {
    let trimmed = words.trim();
    if let Some(rest) = trimmed.strip_prefix("set relay ") {
        let dir = slot().lock().unwrap().state_dir.clone();
        return Some(if allowed {
            handle_set(dir.as_deref(), rest)
        } else {
            "only root and the computer's owner may change relay settings\n".into()
        });
    }
    if trimmed == "clear relay" {
        let dir = slot().lock().unwrap().state_dir.clone();
        return Some(if allowed {
            handle_clear(dir.as_deref())
        } else {
            "only root and the computer's owner may change relay settings\n".into()
        });
    }
    None
}
