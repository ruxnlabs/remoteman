//! Background relay authentication, keepalive, and UDP -> TLS/TCP fallback loop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::identity::sign_pkcs8;
use crate::magic::{RelayState, WanRelay};
use crate::relay_tls::{DropOldestQueue, TlsInboundQueue, run_tls_session};
use crate::relay_wire::{
    RmrPacket, auth_transcript, encode_auth, encode_hello, encode_keepalive, parse_rmr,
};

const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
const UDP_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(1200);
const RECONNECT_BACKOFF: Duration = Duration::from_secs(2);

#[allow(clippy::too_many_arguments)]
pub async fn run_relay_loop(
    sock: Arc<UdpSocket>,
    cfg: WanRelay,
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    mut ctrl_rx: mpsc::Receiver<Vec<u8>>,
    state_tx: watch::Sender<RelayState>,
    udp_active_tx: watch::Sender<bool>,
    tls_out: DropOldestQueue,
    tls_in: TlsInboundQueue,
    active_tls: Arc<AtomicBool>,
    mut shutdown: watch::Receiver<bool>,
) {
    let token = cfg.token.clone().unwrap_or_default().into_bytes();
    let hello = match encode_hello(&cert_der, &token) {
        Ok(p) => p,
        Err(e) => {
            let _ = state_tx.send(RelayState::Error(format!("encode HELLO: {e}")));
            return;
        }
    };

    let mut use_tls = cfg.tls_only && cfg.tls_addr.is_some();

    'outer: loop {
        if *shutdown.borrow() {
            return;
        }

        if use_tls && let Some(tls_addr) = cfg.tls_addr {
            active_tls.store(true, Ordering::Relaxed);
            let _ = udp_active_tx.send(false);
            let res = run_tls_session(
                tls_addr,
                cfg.tls_server_name.as_deref(),
                cfg.tls_cert_fp.as_deref(),
                &cert_der,
                &token,
                &key_der,
                &tls_out,
                &tls_in,
                &state_tx,
                &mut shutdown,
            )
            .await;
            if *shutdown.borrow() {
                return;
            }
            if let Err(e) = res {
                let msg = format!("{e:#}");
                tracing::debug!(%tls_addr, error = %msg, "TLS relay session ended");
                if msg.contains("code ") || msg.contains("fingerprint mismatch") {
                    let _ = state_tx.send(RelayState::Error(msg));
                }
                tokio::time::sleep(RECONNECT_BACKOFF).await;
            }
            continue;
        }

        active_tls.store(false, Ordering::Relaxed);
        let (observed, ttl_secs) = loop {
            if *shutdown.borrow() {
                return;
            }
            if sock.send_to(&hello, cfg.addr).await.is_err() {
                if cfg.tls_addr.is_some() {
                    use_tls = true;
                    continue 'outer;
                }
                tokio::time::sleep(RECONNECT_BACKOFF).await;
                continue;
            }
            let challenge_pkt = match wait_ctrl(&mut ctrl_rx, UDP_HANDSHAKE_TIMEOUT).await {
                Some(Some(raw)) => raw,
                Some(None) => return,
                None => {
                    if cfg.tls_addr.is_some() {
                        tracing::info!(
                            udp = %cfg.addr,
                            tls = ?cfg.tls_addr,
                            "UDP relay timed out, falling back to TLS/TCP"
                        );
                        use_tls = true;
                        continue 'outer;
                    }
                    continue;
                }
            };
            let (nonce, observed) = match parse_rmr(&challenge_pkt) {
                Ok(RmrPacket::Challenge { nonce, observed }) => (nonce, observed),
                Ok(RmrPacket::AuthErr { code, message }) => {
                    let _ = state_tx.send(RelayState::Error(format!("code {code}: {message}")));
                    tokio::time::sleep(RECONNECT_BACKOFF).await;
                    continue;
                }
                _ => continue,
            };
            let sig = match sign_pkcs8(&key_der, &auth_transcript(&nonce, cfg.addr)) {
                Ok(s) => s,
                Err(e) => {
                    let _ = state_tx.send(RelayState::Error(format!("sign AUTH: {e}")));
                    return;
                }
            };
            let auth = match encode_auth(&nonce, &sig) {
                Ok(p) => p,
                Err(e) => {
                    let _ = state_tx.send(RelayState::Error(format!("encode AUTH: {e}")));
                    return;
                }
            };
            if sock.send_to(&auth, cfg.addr).await.is_err() {
                tokio::time::sleep(RECONNECT_BACKOFF).await;
                continue;
            }
            let auth_resp = match wait_ctrl(&mut ctrl_rx, UDP_HANDSHAKE_TIMEOUT).await {
                Some(Some(raw)) => raw,
                Some(None) => return,
                None => {
                    if cfg.tls_addr.is_some() {
                        use_tls = true;
                        continue 'outer;
                    }
                    continue;
                }
            };
            match parse_rmr(&auth_resp) {
                Ok(RmrPacket::AuthOk { ttl_secs }) => break (observed, ttl_secs),
                Ok(RmrPacket::AuthErr { code, message }) => {
                    let _ = state_tx.send(RelayState::Error(format!("code {code}: {message}")));
                    tokio::time::sleep(RECONNECT_BACKOFF).await;
                    continue;
                }
                _ => continue,
            }
        };

        let _ = udp_active_tx.send(true);
        let _ = state_tx.send(RelayState::Authenticated {
            observed,
            ttl_secs,
            via_tls: false,
        });
        let refresh_every = Duration::from_secs(((ttl_secs as u64).max(16) * 3) / 4);
        let last_reauth = Instant::now();
        let mut ka_tick = tokio::time::interval(KEEPALIVE_INTERVAL);
        ka_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ka_tick.tick().await;

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        return;
                    }
                }
                _ = ka_tick.tick() => {
                    let _ = sock.send_to(&encode_keepalive(), cfg.addr).await;
                    if last_reauth.elapsed() >= refresh_every {
                        continue 'outer;
                    }
                }
                pkt = ctrl_rx.recv() => {
                    match pkt {
                        None => return,
                        Some(raw) => {
                            if let Ok(RmrPacket::AuthErr { code, message }) = parse_rmr(&raw) {
                                let _ = state_tx.send(RelayState::Error(format!("code {code}: {message}")));
                                continue 'outer;
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn wait_ctrl(
    ctrl_rx: &mut mpsc::Receiver<Vec<u8>>,
    timeout: Duration,
) -> Option<Option<Vec<u8>>> {
    tokio::time::timeout(timeout, ctrl_rx.recv()).await.ok()
}
