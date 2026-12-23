//! C FFI helpers for WAN relay configuration, host startup with options, and path/status queries.

use std::ffi::c_char;
use std::path::PathBuf;

use crate::ffi::{RmHostCallbacks, report, text};
use crate::host::{Host, HostOptions};
use crate::{Client, Placement, RelayConfig};

pub(crate) struct ClientFfiOptions {
    pub placement: Placement,
    pub unlock: Option<String>,
    pub unlock_pin: Option<String>,
    pub expect_fingerprint: Option<String>,
    pub attach_only: bool,
    pub headroom: f32,
    pub relay: RelayConfig,
}

impl Default for ClientFfiOptions {
    fn default() -> Self {
        Self {
            placement: Placement::Extend,
            unlock: None,
            unlock_pin: None,
            expect_fingerprint: None,
            attach_only: false,
            headroom: 0.0,
            relay: RelayConfig::default(),
        }
    }
}

pub(crate) fn parse_client_options(options: &str) -> Result<ClientFfiOptions, String> {
    let mut out = ClientFfiOptions::default();
    for pair in options.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("unknown option {pair}"));
        };
        if key == "hdr" {
            out.headroom = value.parse().unwrap_or(0.0);
            continue;
        }
        match out.relay.apply_ffi_kv(key, value) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => return Err(format!("{e:#}")),
        }
        match (key, value) {
            ("placement", "extend") => out.placement = Placement::Extend,
            ("placement", "main") => out.placement = Placement::Main,
            ("placement", "only") => out.placement = Placement::Only,
            ("placement", "mirror") => out.placement = Placement::Mirror,
            ("way-in", "attach") => out.attach_only = true,
            ("way-in", "any") => out.attach_only = false,
            ("unlock-pin", pin) => out.unlock_pin = Some(pin.to_ascii_lowercase()),
            ("expect-fp", fp) => {
                let fp = fp.trim().to_ascii_lowercase();
                if !fp.is_empty() {
                    if fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("expect-fp must be 64 hex characters".into());
                    }
                    out.expect_fingerprint = Some(fp);
                }
            }
            ("unlock-hex", hex) => {
                let bytes = crate::wan_relay::from_hex(hex)
                    .ok_or_else(|| "unlock-hex is not hex of UTF-8 text".to_owned())?;
                out.unlock = Some(
                    String::from_utf8(bytes)
                        .map_err(|_| "unlock-hex is not hex of UTF-8 text".to_owned())?,
                );
            }
            _ => return Err(format!("unknown option {pair}")),
        }
    }
    Ok(out)
}

pub(crate) fn parse_host_options(options: &str) -> Result<RelayConfig, String> {
    let mut relay = RelayConfig::default();
    for pair in options.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("unknown option {pair}"));
        };
        match relay.apply_ffi_kv(key, value) {
            Ok(true) => {}
            Ok(false) => return Err(format!("unknown option {pair}")),
            Err(e) => return Err(format!("{e:#}")),
        }
    }
    Ok(relay)
}

/// Active transport path for `client`: `0` unknown, `1` direct, `2` relayed UDP, `3` relayed TLS.
///
/// # Safety
/// `client` must come from `rm_client_connect` (or be null, returning 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_connection_path(client: *const Client) -> u8 {
    if client.is_null() {
        return 0;
    }
    unsafe { &*client }.connection_path().as_u8()
}

/// Start a host with `;`-delimited optional `options` (`relay=`, `relay-tls=`, `relay-tls-fp=`,
/// `relay-token-hex=`). If `options` is null or empty, behaves identically to `rm_host_start`.
///
/// # Safety
/// Strings must be valid C strings (`options` may be null) and `err` writable for `err_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_start_with_options(
    listen: *const c_char,
    state_dir: *const c_char,
    name: *const c_char,
    os: *const c_char,
    features: *const c_char,
    pair: i32,
    options: *const c_char,
    callbacks: RmHostCallbacks,
    err: *mut c_char,
    err_len: usize,
) -> *mut Host {
    let (listen, state, name, os, features, options) = unsafe {
        (
            text(listen),
            text(state_dir),
            text(name),
            text(os),
            text(features),
            text(options),
        )
    };
    let listen = match listen.parse() {
        Ok(a) => a,
        Err(_) => {
            report(err, err_len, &format!("{listen} isn't an address and port"));
            return std::ptr::null_mut();
        }
    };
    let relay_cfg = match parse_host_options(&options) {
        Ok(c) => c,
        Err(msg) => {
            report(err, err_len, &msg);
            return std::ptr::null_mut();
        }
    };
    let wan_relay = match relay_cfg.resolve() {
        Ok(r) => r,
        Err(e) => {
            report(err, err_len, &format!("{e:#}"));
            return std::ptr::null_mut();
        }
    };
    let features = features
        .split(',')
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(str::to_owned)
        .collect();
    match Host::start(
        HostOptions {
            listen,
            state: PathBuf::from(state),
            name,
            os,
            features,
            pair: pair != 0,
            input_mode: Default::default(),
            test_drop_one_in: None,
            wan_relay,
        },
        callbacks,
    ) {
        Ok(h) => Box::into_raw(Box::new(h)),
        Err(e) => {
            report(err, err_len, &format!("{e:#}"));
            std::ptr::null_mut()
        }
    }
}

/// Write `{"state":"...","observed":...,"error":...,"client_path":"..."}` into `out`.
/// Returns the full JSON length (`>= len` means truncated).
///
/// # Safety
/// `host` must come from `rm_host_start` / `rm_host_start_with_options`; `out` writable for `len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_relay_status_json(
    host: *const Host,
    out: *mut c_char,
    len: usize,
) -> usize {
    if host.is_null() {
        report(out, len, "");
        return 0;
    }
    let h = unsafe { &*host };
    let status = h.relay_status();
    let json = serde_json::json!({
        "state": status.state,
        "observed": status.observed,
        "error": status.error,
        "client_path": h.client_connection_path().as_str(),
    })
    .to_string();
    report(out, len, &json);
    json.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_and_host_option_parsers_roundtrip() {
        let fp = "ab".repeat(32);
        let opts = format!(
            "placement=main;hdr=4.0;way-in=attach;expect-fp={fp};relay=127.0.0.1:3478;relay-tls=127.0.0.1:443;relay-tls-fp={fp};relay-token-hex=736563726574"
        );
        let parsed = parse_client_options(&opts).unwrap();
        assert_eq!(parsed.placement, Placement::Main);
        assert_eq!(parsed.headroom, 4.0);
        assert!(parsed.attach_only);
        assert_eq!(parsed.expect_fingerprint.as_deref(), Some(fp.as_str()));
        assert_eq!(parsed.relay.addr, "127.0.0.1:3478");
        assert_eq!(parsed.relay.tls_addr.as_deref(), Some("127.0.0.1:443"));
        assert_eq!(parsed.relay.tls_cert_fp.as_deref(), Some(fp.as_str()));
        assert_eq!(parsed.relay.token.as_deref(), Some("secret"));

        let host_cfg = parse_host_options(&parsed.relay.to_ffi_options()).unwrap();
        assert_eq!(host_cfg, parsed.relay);
        assert!(parse_client_options("expect-fp=bad").is_err());
        assert!(parse_host_options("unknown=1").is_err());
        assert_eq!(unsafe { rm_client_connection_path(std::ptr::null()) }, 0);
        assert_eq!(unsafe { rm_host_relay_status_json(std::ptr::null(), std::ptr::null_mut(), 0) }, 0);
    }
}
