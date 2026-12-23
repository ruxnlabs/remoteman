//! Shared WAN relay configuration, path reporting, pairing links, and LAN-first connection
//! fallback on top of `remoteman-transport`'s `MagicSocket`.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use remoteman_transport::{
    Connection, Endpoint, Expect, Identity, MagicSocket, PeerPath, RelayState, TransportTelemetry,
    WanRelay, parse_fingerprint,
};
use serde::{Deserialize, Serialize};

pub const DEFAULT_RELAY_UDP_PORT: u16 = 3478;
pub const DEFAULT_RELAY_TLS_PORT: u16 = 443;
const DNS_TIMEOUT: Duration = Duration::from_millis(1500);
const LAN_HEAD_START: Duration = Duration::from_millis(1500);

/// User-configurable self-hosted `remoteman-relay` settings shared by hosts and viewers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayConfig {
    /// Relay UDP endpoint `host[:port]` (default port `3478`) or `tls://host[:port]` (default
    /// port `443`, TLS-only). Empty disables relay.
    #[serde(default)]
    pub addr: String,
    /// Optional TLS/TCP fallback endpoint `host[:port]` (default port `443`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_addr: Option<String>,
    /// Optional 64-hex SHA-256 certificate pin for the relay TLS listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_cert_fp: Option<String>,
    /// Optional shared secret or stateless `rmt1` bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl RelayConfig {
    pub fn is_configured(&self) -> bool {
        !self.addr.trim().is_empty()
            || self.tls_addr.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    pub fn normalized(mut self) -> Self {
        self.addr = self.addr.trim().to_owned();
        self.tls_addr = clean_opt(self.tls_addr);
        self.tls_cert_fp = clean_opt(self.tls_cert_fp).map(|s| s.to_ascii_lowercase());
        self.token = clean_opt(self.token);
        self
    }

    /// Return a public copy safe for pairing links and logs (strips `token`).
    pub fn without_token(&self) -> Self {
        let mut c = self.clone().normalized();
        c.token = None;
        c
    }

    /// Resolve hostnames and validate fields into a transport [`WanRelay`].
    /// Returns `Ok(None)` when unconfigured.
    pub fn resolve(&self) -> Result<Option<WanRelay>> {
        let cfg = self.clone().normalized();
        if !cfg.is_configured() {
            return Ok(None);
        }
        if let Some(fp) = &cfg.tls_cert_fp {
            validate_hex_fp(fp).context("invalid relay TLS certificate fingerprint")?;
        }
        let token = cfg.token;
        if let Some(host_port) = cfg.addr.strip_prefix("tls://") {
            let (tls_addr, sni) = resolve_host_port(host_port, DEFAULT_RELAY_TLS_PORT, "relay")?;
            return Ok(Some(WanRelay {
                addr: tls_addr,
                token,
                tls_addr: Some(tls_addr),
                tls_server_name: sni,
                tls_cert_fp: cfg.tls_cert_fp,
                tls_only: true,
            }));
        }
        if cfg.addr.is_empty() {
            let raw_tls = cfg.tls_addr.as_deref().unwrap_or("");
            let clean = raw_tls.strip_prefix("tls://").unwrap_or(raw_tls);
            let (tls_addr, sni) = resolve_host_port(clean, DEFAULT_RELAY_TLS_PORT, "relay_tls")?;
            return Ok(Some(WanRelay {
                addr: tls_addr,
                token,
                tls_addr: Some(tls_addr),
                tls_server_name: sni,
                tls_cert_fp: cfg.tls_cert_fp,
                tls_only: true,
            }));
        }
        let (addr, _) = resolve_host_port(&cfg.addr, DEFAULT_RELAY_UDP_PORT, "relay")?;
        let (tls_addr, tls_server_name) = match &cfg.tls_addr {
            Some(raw_tls) => {
                let clean = raw_tls.strip_prefix("tls://").unwrap_or(raw_tls);
                let (a, sni) = resolve_host_port(clean, DEFAULT_RELAY_TLS_PORT, "relay_tls")?;
                (Some(a), sni)
            }
            None => (None, None),
        };
        Ok(Some(WanRelay {
            addr,
            token,
            tls_addr,
            tls_server_name,
            tls_cert_fp: cfg.tls_cert_fp,
            tls_only: false,
        }))
    }

    /// Encode non-empty fields as `;`-delimited FFI option pairs (`relay=...;relay-tls=...`).
    pub fn to_ffi_options(&self) -> String {
        let cfg = self.clone().normalized();
        let mut parts = Vec::new();
        if !cfg.addr.is_empty() {
            parts.push(format!("relay={}", cfg.addr));
        }
        if let Some(tls) = cfg.tls_addr {
            parts.push(format!("relay-tls={tls}"));
        }
        if let Some(fp) = cfg.tls_cert_fp {
            parts.push(format!("relay-tls-fp={fp}"));
        }
        if let Some(token) = cfg.token {
            parts.push(format!("relay-token-hex={}", to_hex(token.as_bytes())));
        }
        parts.join(";")
    }

    /// Apply one `key=value` FFI option pair. Returns `Ok(true)` if recognized as a relay key.
    pub fn apply_ffi_kv(&mut self, key: &str, value: &str) -> Result<bool> {
        match key {
            "relay" => self.addr = value.trim().to_owned(),
            "relay-tls" => self.tls_addr = clean_opt(Some(value.to_owned())),
            "relay-tls-fp" => {
                let fp = clean_opt(Some(value.to_owned())).map(|s| s.to_ascii_lowercase());
                if let Some(ref f) = fp {
                    validate_hex_fp(f).context("invalid relay-tls-fp")?;
                }
                self.tls_cert_fp = fp;
            }
            "relay-token-hex" => {
                let bytes = from_hex(value).context("relay-token-hex is not valid hex")?;
                let token = String::from_utf8(bytes)
                    .context("relay-token-hex is not valid UTF-8 text")?;
                self.token = clean_opt(Some(token));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Pick the per-computer override when configured, otherwise the global relay.
    pub fn effective<'a>(override_cfg: Option<&'a RelayConfig>, global: &'a RelayConfig) -> Option<&'a RelayConfig> {
        if let Some(ov) = override_cfg
            && ov.is_configured()
        {
            return Some(ov);
        }
        global.is_configured().then_some(global)
    }
}

/// Active transport path for a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum ConnectionPath {
    #[default]
    Unknown = 0,
    Direct = 1,
    RelayedUdp = 2,
    RelayedTls = 3,
}

impl ConnectionPath {
    pub fn for_peer(magic: Option<&MagicSocket>, fingerprint: Option<&str>) -> Self {
        match (magic, fingerprint) {
            (Some(m), Some(f)) => parse_fingerprint(f).map_or(Self::Unknown, |b| match m.peer_path(&b) {
                PeerPath::Unknown => Self::Direct,
                other => Self::from_peer_path(other),
            }),
            (_, Some(_)) => Self::Direct,
            (_, None) => Self::Unknown,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Direct => "direct",
            Self::RelayedUdp => "relayed_udp",
            Self::RelayedTls => "relayed_tls",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Direct => "Direct",
            Self::RelayedUdp => "Relayed (UDP)",
            Self::RelayedTls => "Relayed (TLS)",
        }
    }

    pub fn from_peer_path(path: PeerPath) -> Self {
        match path {
            PeerPath::Unknown => Self::Unknown,
            PeerPath::DirectUdp(_) => Self::Direct,
            PeerPath::RelayedUdp => Self::RelayedUdp,
            PeerPath::RelayedTls => Self::RelayedTls,
        }
    }
}

/// Host or client relay registration status suitable for JSON status endpoints and UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayStatus {
    /// `"off"`, `"connecting"`, `"connected"`, `"connected_tls"`, or `"error"`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RelayStatus {
    pub fn off() -> Self {
        Self { state: "off".into(), observed: None, error: None }
    }

    pub fn from_magic(magic: Option<&MagicSocket>) -> Self {
        let Some(magic) = magic else { return Self::off() };
        match magic.relay_state() {
            None => Self::off(),
            Some(RelayState::Connecting) => Self {
                state: "connecting".into(),
                observed: None,
                error: None,
            },
            Some(RelayState::Authenticated { observed, via_tls, .. }) => Self {
                state: if via_tls { "connected_tls" } else { "connected" }.into(),
                observed: Some(observed.to_string()),
                error: None,
            },
            Some(RelayState::Error(msg)) => Self {
                state: "error".into(),
                observed: None,
                error: Some(msg),
            },
        }
    }
}

/// Parsed `remoteman://pair?...` invite link carrying optional relay parameters (never `token`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairLink {
    pub name: String,
    pub addresses: Vec<String>,
    pub fingerprint: String,
    pub relay: Option<String>,
    pub relay_tls: Option<String>,
    pub relay_tls_fp: Option<String>,
}

impl PairLink {
    pub fn to_url(&self) -> String {
        let mut q = vec![
            format!("v=0"),
            format!("name={}", pct_encode(&self.name)),
            format!("addr={}", pct_encode(&self.addresses.join(","))),
            format!("fp={}", pct_encode(&self.fingerprint.to_ascii_lowercase())),
        ];
        if let Some(r) = self.relay.as_deref().filter(|s| !s.trim().is_empty()) {
            q.push(format!("relay={}", pct_encode(r.trim())));
        }
        if let Some(r) = self.relay_tls.as_deref().filter(|s| !s.trim().is_empty()) {
            q.push(format!("relay_tls={}", pct_encode(r.trim())));
        }
        if let Some(r) = self.relay_tls_fp.as_deref().filter(|s| !s.trim().is_empty()) {
            q.push(format!("relay_tls_fp={}", pct_encode(&r.trim().to_ascii_lowercase())));
        }
        format!("remoteman://pair?{}", q.join("&"))
    }

    pub fn relay_config(&self) -> Option<RelayConfig> {
        let cfg = RelayConfig {
            addr: self.relay.clone().unwrap_or_default(),
            tls_addr: self.relay_tls.clone(),
            tls_cert_fp: self.relay_tls_fp.clone(),
            token: None,
        }
        .normalized();
        cfg.is_configured().then_some(cfg)
    }

    pub fn primary_address(&self) -> String {
        if let Some(first) = self.addresses.first() {
            first.clone()
        } else {
            format!("relay:{}", self.fingerprint)
        }
    }
}

/// Parse a `remoteman://pair?v=0&name=...&addr=...&fp=...[&relay=...&relay_tls=...&relay_tls_fp=...]` link.
pub fn parse_pair_link(text: &str) -> Option<PairLink> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("remoteman://pair?")?;
    let mut name = String::new();
    let mut addresses = Vec::new();
    let mut fp = String::new();
    let mut relay = None;
    let mut relay_tls = None;
    let mut relay_tls_fp = None;
    for pair in rest.split('&') {
        let (k, v) = pair.split_once('=')?;
        let val = pct_decode(v)?;
        match k {
            "name" => name = val,
            "addr" => {
                addresses = val
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "fp" => fp = val.trim().to_ascii_lowercase(),
            "relay" => relay = clean_opt(Some(val)),
            "relay_tls" => relay_tls = clean_opt(Some(val)),
            "relay_tls_fp" => relay_tls_fp = clean_opt(Some(val)).map(|s| s.to_ascii_lowercase()),
            _ => {}
        }
    }
    if fp.len() < 32 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let has_relay = relay.is_some() || relay_tls.is_some();
    if addresses.is_empty() && !has_relay {
        return None;
    }
    Some(PairLink { name, addresses, fingerprint: fp, relay, relay_tls, relay_tls_fp })
}

pub(crate) type ConnectOutcome = (Endpoint, Connection, String, Option<Arc<MagicSocket>>, bool);

/// Connect direct LAN-first, automatically falling back to `wan_relay` (with concurrent race
/// after `LAN_HEAD_START`) when direct DNS/UDP fails or stalls and the host fingerprint is known.
pub(crate) async fn connect_lan_then_relay(
    host: &str,
    wan_relay: Option<WanRelay>,
    identity: Arc<Identity>,
    expect: Expect,
    telemetry: Arc<TransportTelemetry>,
) -> Result<ConnectOutcome> {
    let Some(relay) = wan_relay else {
        let addrs = resolve_direct(host).await?;
        let (ep, conn, fp) = remoteman_transport::connect_any_with_telemetry(
            &addrs, &identity, expect, telemetry,
        )
        .await?;
        return Ok((ep, conn, fp, None, false));
    };

    let host_fp = match &expect {
        Expect::Fingerprint(fp) => Some((fp.clone(), parse_fingerprint(fp)?)),
        Expect::Anyone => None,
    };
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.starts_with("relay:") {
        let Some((_, fp_bytes)) = host_fp else {
            bail!("connecting via WAN relay requires the host's key fingerprint");
        };
        let (ep, conn, fp, magic) = remoteman_transport::connect_via_relay_with_telemetry(
            relay, fp_bytes, &identity, expect, telemetry,
        )
        .await?;
        return Ok((ep, conn, fp, Some(magic), true));
    }

    let addrs = match tokio::time::timeout(DNS_TIMEOUT, resolve_direct(trimmed)).await {
        Ok(Ok(list)) => list,
        Ok(Err(e)) => {
            if let Some((_, fp_bytes)) = host_fp {
                let (ep, conn, fp, magic) = remoteman_transport::connect_via_relay_with_telemetry(
                    relay, fp_bytes, &identity, expect, telemetry,
                )
                .await?;
                return Ok((ep, conn, fp, Some(magic), true));
            }
            return Err(anyhow::anyhow!(
                "{e:#} (to connect over WAN relay, pair on LAN first or provide the host's key fingerprint)"
            ));
        }
        Err(_) => {
            if let Some((_, fp_bytes)) = host_fp {
                let (ep, conn, fp, magic) = remoteman_transport::connect_via_relay_with_telemetry(
                    relay, fp_bytes, &identity, expect, telemetry,
                )
                .await?;
                return Ok((ep, conn, fp, Some(magic), true));
            }
            bail!("look up {trimmed} timed out (to connect over WAN relay, pair on LAN first or provide the host's key fingerprint)");
        }
    };

    let Some((fp_hex, fp_bytes)) = host_fp else {
        return remoteman_transport::connect_any_with_telemetry(&addrs, &identity, expect, telemetry)
            .await
            .map(|(ep, conn, fp)| (ep, conn, fp, None, false))
            .map_err(|e| {
                anyhow::anyhow!(
                    "{e:#} (to connect over WAN relay, pair on LAN first or provide the host's key fingerprint)"
                )
            });
    };

    let direct_id = Arc::clone(&identity);
    let direct_tel = Arc::clone(&telemetry);
    let direct_exp = Expect::Fingerprint(fp_hex.clone());
    let mut direct_task = tokio::spawn(async move {
        remoteman_transport::connect_any_with_telemetry(&addrs, &direct_id, direct_exp, direct_tel)
            .await
            .map(|(ep, conn, fp)| (ep, conn, fp, None, false))
    });

    // Give LAN a brief head start so local connections never touch the relay.
    let direct_early = tokio::select! {
        res = &mut direct_task => Some(res),
        _ = tokio::time::sleep(LAN_HEAD_START) => None,
    };
    if let Some(Ok(Ok(won))) = direct_early {
        return Ok(won);
    }
    let mut direct_err = None;
    let mut direct_done = false;
    if let Some(finished) = direct_early {
        direct_done = true;
        match finished {
            Ok(Err(e)) if is_identity_or_refusal(&e) => return Err(e),
            Ok(Err(e)) => direct_err = Some(e),
            Err(e) => direct_err = Some(e.into()),
            Ok(Ok(_)) => unreachable!(),
        }
    }

    let relay_id = Arc::clone(&identity);
    let relay_tel = Arc::clone(&telemetry);
    let relay_exp = Expect::Fingerprint(fp_hex);
    let mut relay_task = tokio::spawn(async move {
        remoteman_transport::connect_via_relay_with_telemetry(
            relay, fp_bytes, &relay_id, relay_exp, relay_tel,
        )
        .await
        .map(|(ep, conn, fp, magic)| (ep, conn, fp, Some(magic), true))
    });

    if direct_done {
        return match relay_task.await {
            Ok(Ok(won)) => Ok(won),
            Ok(Err(e)) => Err(direct_err.unwrap_or(e)),
            Err(e) => Err(direct_err.unwrap_or_else(|| e.into())),
        };
    }

    tokio::select! {
        res = &mut direct_task => match res {
            Ok(Ok(won)) => {
                relay_task.abort();
                Ok(won)
            }
            Ok(Err(e)) if is_identity_or_refusal(&e) => {
                relay_task.abort();
                Err(e)
            }
            other => {
                let d_err = match other {
                    Ok(Err(e)) => Some(e),
                    Err(e) => Some(e.into()),
                    Ok(Ok(_)) => unreachable!(),
                };
                match relay_task.await {
                    Ok(Ok(won)) => Ok(won),
                    Ok(Err(e)) => Err(d_err.unwrap_or(e)),
                    Err(e) => Err(d_err.unwrap_or_else(|| e.into())),
                }
            }
        },
        res = &mut relay_task => match res {
            Ok(Ok(won)) => {
                direct_task.abort();
                Ok(won)
            }
            other => {
                let r_err = match other {
                    Ok(Err(e)) => e,
                    Err(e) => e.into(),
                    Ok(Ok(_)) => unreachable!(),
                };
                match direct_task.await {
                    Ok(Ok(won)) => Ok(won),
                    _ => Err(r_err),
                }
            }
        }
    }
}

async fn resolve_direct(host: &str) -> Result<Vec<SocketAddr>> {
    let owned = host.to_owned();
    let list = tokio::task::spawn_blocking(move || {
        owned
            .to_socket_addrs()
            .with_context(|| format!("look up {owned}"))
            .map(remoteman_transport::connect_order)
    })
    .await
    .context("DNS lookup task failed")??;
    anyhow::ensure!(!list.is_empty(), "no such host");
    Ok(list)
}

fn is_identity_or_refusal(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}");
    text.contains("isn't the host")
        || text.contains("the host refused")
        || text.contains("certificate")
}

fn clean_opt(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn validate_hex_fp(fp: &str) -> Result<()> {
    anyhow::ensure!(
        fp.len() == 64 && fp.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected 64 hex characters"
    );
    Ok(())
}

fn resolve_host_port(raw: &str, default_port: u16, label: &str) -> Result<(SocketAddr, Option<String>)> {
    let trimmed = raw.trim();
    anyhow::ensure!(!trimmed.is_empty(), "empty {label} address");
    if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        return Ok((sa, Some(sa.ip().to_string())));
    }
    let with_port = if trimmed.starts_with('[') {
        if trimmed.contains("]:") {
            trimmed.to_owned()
        } else {
            format!("{trimmed}:{default_port}")
        }
    } else if trimmed.contains(':') {
        trimmed.to_owned()
    } else {
        format!("{trimmed}:{default_port}")
    };
    let sni = if with_port.starts_with('[') {
        with_port.strip_prefix('[').and_then(|s| s.split(']').next()).map(str::to_owned)
    } else {
        with_port.rsplit_once(':').map(|(h, _)| h.to_owned())
    };
    let addr = with_port
        .to_socket_addrs()
        .with_context(|| format!("resolve {label} '{raw}'"))?
        .next()
        .with_context(|| format!("no address found for {label} '{raw}'"))?;
    Ok((addr, sni))
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect()
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn pct_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                let hi = bytes.get(i + 1)?;
                let lo = bytes.get(i + 2)?;
                let raw = [*hi, *lo];
                let pair = std::str::from_utf8(&raw).ok()?;
                out.push(u8::from_str_radix(pair, 16).ok()?);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_config_resolve_and_ffi_roundtrip() {
        assert_eq!(RelayConfig::default().resolve().unwrap(), None);

        let cfg = RelayConfig {
            addr: "127.0.0.1".into(),
            tls_addr: Some("127.0.0.1".into()),
            tls_cert_fp: Some("AA".repeat(32)),
            token: Some("sec;ret=1".into()),
        };
        let resolved = cfg.resolve().unwrap().unwrap();
        assert_eq!(resolved.addr, "127.0.0.1:3478".parse().unwrap());
        assert_eq!(resolved.tls_addr, Some("127.0.0.1:443".parse().unwrap()));
        assert!(!resolved.tls_only);
        assert_eq!(resolved.tls_cert_fp.as_deref(), Some("aa".repeat(32).as_str()));
        assert_eq!(resolved.token.as_deref(), Some("sec;ret=1"));

        let tls_only = RelayConfig { addr: "tls://127.0.0.1".into(), ..Default::default() };
        let res_tls = tls_only.resolve().unwrap().unwrap();
        assert!(res_tls.tls_only);
        assert_eq!(res_tls.tls_addr, Some("127.0.0.1:443".parse().unwrap()));

        let ffi = cfg.to_ffi_options();
        let mut parsed = RelayConfig::default();
        for kv in ffi.split(';') {
            let (k, v) = kv.split_once('=').unwrap();
            assert!(parsed.apply_ffi_kv(k, v).unwrap());
        }
        assert_eq!(parsed, cfg.normalized());
    }

    #[test]
    fn pair_link_roundtrip_and_relay_only() {
        let fp = "0123456789abcdef".repeat(4);
        let link = PairLink {
            name: "Nick's PC".into(),
            addresses: vec!["10.0.0.5:7791".into(), "192.168.1.2:7791".into()],
            fingerprint: fp.clone(),
            relay: Some("relay.example.com:3478".into()),
            relay_tls: Some("relay.example.com:443".into()),
            relay_tls_fp: Some("ab".repeat(32)),
        };
        let parsed = parse_pair_link(&link.to_url()).expect("parse link");
        assert_eq!(parsed, link);
        assert_eq!(parsed.primary_address(), "10.0.0.5:7791");
        assert_eq!(parsed.relay_config().unwrap().token, None);

        let relay_only = PairLink {
            name: "Remote".into(),
            addresses: vec![],
            fingerprint: fp.clone(),
            relay: Some("relay.example.com:3478".into()),
            relay_tls: None,
            relay_tls_fp: None,
        };
        let parsed_ro = parse_pair_link(&relay_only.to_url()).expect("parse relay-only");
        assert_eq!(parsed_ro.primary_address(), format!("relay:{fp}"));
        assert!(parse_pair_link(&format!("remoteman://pair?v=0&fp={fp}")).is_none());
    }
}
