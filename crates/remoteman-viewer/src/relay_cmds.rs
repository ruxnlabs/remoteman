//! WAN relay configuration resolution, `remoteman://pair` parsing, and GPUI command handlers
//! for the Linux viewer (`remoteman-viewer`).

use remoteman_core::{RelayConfig, WanRelay, parse_pair_link};
use serde_json::{Value, json};

use crate::store::{Computer, Store, with_port};

pub fn resolve_for(store: &Store, address: &str, cli: Option<&RelayConfig>) -> Option<WanRelay> {
    let comp = store.find(address).map(|c| &c.relay).filter(|c| c.is_configured());
    let cli_cfg = cli.filter(|c| c.is_configured());
    let mut picked = comp.or(cli_cfg).or_else(|| store.settings.relay.is_configured().then_some(&store.settings.relay))?.clone();
    if picked.token.is_none() {
        picked.token = cli_cfg.and_then(|c| c.token.clone()).or_else(|| store.settings.relay.token.clone());
    }
    match picked.resolve() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("remoteman: WAN relay config ignored ({e:#})");
            None
        }
    }
}

pub fn settings_json(cfg: &RelayConfig) -> Value {
    json!({
        "addr": cfg.addr,
        "tls_addr": cfg.tls_addr.clone().unwrap_or_default(),
        "tls_cert_fp": cfg.tls_cert_fp.clone().unwrap_or_default(),
        "token": cfg.token.clone().unwrap_or_default(),
    })
}

pub fn computer_json(c: &Computer) -> Value {
    json!({
        "addr": c.relay.addr,
        "tls_addr": c.relay.tls_addr.clone().unwrap_or_default(),
        "tls_cert_fp": c.relay.tls_cert_fp.clone().unwrap_or_default(),
    })
}

pub fn handle_set_relay(store: &mut Store, v: &Value) {
    let opt = |k: &str| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    store.settings.relay = RelayConfig {
        addr: v.get("addr").and_then(Value::as_str).unwrap_or_default().trim().to_owned(),
        tls_addr: opt("tls_addr"),
        tls_cert_fp: opt("tls_cert_fp"),
        token: opt("token"),
    }
    .normalized();
    store.save_settings();
}

pub fn handle_set_computer_relay(store: &mut Store, v: &Value) {
    let address = v.get("address").and_then(Value::as_str).unwrap_or_default();
    let addr = v.get("addr").and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    store.update(address, |c| {
        c.relay.addr = addr;
        if c.relay.addr.is_empty() {
            c.relay.tls_addr = None;
            c.relay.tls_cert_fp = None;
        }
    });
}

/// Parse `pair-go` input: supports either a plain address (+ optional `fingerprint` field) or a
/// full `remoteman://pair?...` invite link pasted into the address field.
pub fn parse_pair_go(
    store: &mut Store,
    raw_addr: &str,
    raw_fp: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let typed = raw_addr.trim();
    if typed.is_empty() {
        return Err("Enter the computer's address first.".into());
    }
    if let Some(link) = parse_pair_link(typed) {
        let address = if link.addresses.is_empty() {
            link.primary_address()
        } else {
            with_port(&link.primary_address())
        };
        if let Some(rcfg) = link.relay_config() {
            store.ensure_computer(&address, &link.name);
            store.update(&address, |c| c.relay = rcfg);
        }
        return Ok((address, Some(link.fingerprint)));
    }
    if typed.starts_with("remoteman://") {
        return Err("That pairing link couldn't be read.".into());
    }
    let address = if typed.starts_with("relay:") {
        typed.to_owned()
    } else {
        with_port(typed)
    };
    let fp = raw_fp
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| typed.strip_prefix("relay:").map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()));
    if let Some(ref f) = fp
        && (f.len() != 64 || !f.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("Host key fingerprint must be 64 hex characters.".into());
    }
    if address.starts_with("relay:") && fp.is_none() {
        return Err("Enter the host's 64-hex key fingerprint for a relay-only connection.".into());
    }
    Ok((address, fp))
}
