//! `\0RMD` UDP hole-punching and direct-path liveness loop for `MagicSocket`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::identity::{sign_pkcs8_with_scheme, verify_cert_signature};
use crate::magic::match_socket_family;
use crate::peer_table::{PeerTable, normalize_addr};
use crate::relay_wire::{
    RMD_PUNCH_PING, RMD_PUNCH_PONG, RmdPacket, encode_peer_addrs, encode_rmd_ping,
    encode_rmd_pong, rmd_transcript,
};

const QUERY_COOLDOWN: Duration = Duration::from_secs(3);
const DIRECT_KEEPALIVE_AFTER: Duration = Duration::from_secs(5);
const DIRECT_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const LIVENESS_TICK: Duration = Duration::from_secs(2);
const TX_TTL: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum PunchEvent {
    StartPunch {
        peer_fp: [u8; 32],
    },
    PeerAddrs {
        peer_fp: [u8; 32],
        addrs: Vec<SocketAddr>,
    },
    RmdReceived {
        from: SocketAddr,
        pkt: RmdPacket,
    },
}

#[derive(Default)]
struct PunchBook {
    pending_tx: HashMap<[u8; 16], ([u8; 32], SocketAddr, Instant)>,
    last_query: HashMap<[u8; 32], Instant>,
}

impl PunchBook {
    fn prune(&mut self, now: Instant) {
        self.pending_tx
            .retain(|_, (_, _, at)| now.saturating_duration_since(*at) <= TX_TTL);
        self.last_query
            .retain(|_, at| now.saturating_duration_since(*at) <= QUERY_COOLDOWN * 4);
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_punch_loop(
    sock: Arc<UdpSocket>,
    is_v4_socket: bool,
    our_fp: [u8; 32],
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    relay_addr: SocketAddr,
    peers: Arc<Mutex<PeerTable>>,
    mut rx: mpsc::Receiver<PunchEvent>,
    relay_active_udp: watch::Receiver<bool>,
) {
    let mut book = PunchBook::default();
    let mut tick = tokio::time::interval(LIVENESS_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            ev = rx.recv() => {
                let Some(ev) = ev else { break };
                let now = Instant::now();
                book.prune(now);
                match ev {
                    PunchEvent::StartPunch { peer_fp } => {
                        if !*relay_active_udp.borrow() || peer_fp == our_fp {
                            continue;
                        }
                        if peers.lock().unwrap().lookup_by_fp(&peer_fp).is_some_and(|r| r.direct_addr.is_some()) {
                            continue;
                        }
                        if book.last_query.get(&peer_fp).is_some_and(|t| now.saturating_duration_since(*t) < QUERY_COOLDOWN) {
                            continue;
                        }
                        book.last_query.insert(peer_fp, now);
                        let pkt = encode_peer_addrs(&peer_fp, &[]);
                        let _ = sock.send_to(&pkt, match_socket_family(relay_addr, is_v4_socket)).await;
                    }
                    PunchEvent::PeerAddrs { peer_fp, addrs } => {
                        if peer_fp == our_fp {
                            continue;
                        }
                        let mut cands = Vec::new();
                        {
                            let mut guard = peers.lock().unwrap();
                            if guard.lookup_by_fp(&peer_fp).is_none() {
                                guard.register(peer_fp);
                            }
                            for addr in addrs {
                                if !addr.ip().is_unspecified() && addr.port() != 0 {
                                    guard.record_candidate(&peer_fp, addr);
                                    cands.push(normalize_addr(addr));
                                }
                            }
                        }
                        for cand in cands {
                            send_ping(&sock, is_v4_socket, &our_fp, &cert_der, &key_der, &peer_fp, cand, &mut book, now).await;
                        }
                    }
                    PunchEvent::RmdReceived { from, pkt } => {
                        handle_rmd(&sock, is_v4_socket, &our_fp, &cert_der, &key_der, &peers, from, pkt, &mut book, now).await;
                    }
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                book.prune(now);
                let direct = peers.lock().unwrap().direct_peers();
                for (fp, addr, last_seen) in direct {
                    let idle = last_seen.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                    if idle >= DIRECT_IDLE_TIMEOUT {
                        peers.lock().unwrap().set_direct_addr(&fp, None, now);
                        tracing::info!(peer = %hex::encode(&fp[..4]), %addr, "direct UDP timed out, falling back to relay");
                        if *relay_active_udp.borrow() {
                            book.last_query.insert(fp, now);
                            let _ = sock.send_to(&encode_peer_addrs(&fp, &[]), match_socket_family(relay_addr, is_v4_socket)).await;
                        }
                    } else if idle >= DIRECT_KEEPALIVE_AFTER {
                        send_ping(&sock, is_v4_socket, &our_fp, &cert_der, &key_der, &fp, addr, &mut book, now).await;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_rmd(
    sock: &UdpSocket,
    is_v4_socket: bool,
    our_fp: &[u8; 32],
    our_cert: &[u8],
    our_key: &[u8],
    peers: &Mutex<PeerTable>,
    from: SocketAddr,
    pkt: RmdPacket,
    book: &mut PunchBook,
    now: Instant,
) {
    let from_norm = normalize_addr(from);
    match pkt {
        RmdPacket::Ping {
            src_fp,
            dst_fp,
            tx_id,
            scheme,
            cert_der,
            sig,
        } => {
            if &dst_fp != our_fp {
                return;
            }
            // Verify that the sender holds the private key matching `src_fp` before accepting
            // any candidate address or replying (prevents direct-path hijack & blind reflection).
            let transcript = rmd_transcript(RMD_PUNCH_PING, &src_fp, &dst_fp, &tx_id);
            if !verify_cert_signature(&cert_der, &src_fp, scheme, &sig, &transcript) {
                tracing::debug!(peer = %hex::encode(&src_fp[..4]), %from_norm, "dropped unauthenticated RMD ping");
                return;
            }
            let (known, already_direct) = {
                let mut guard = peers.lock().unwrap();
                let Some(rec) = guard.lookup_by_fp(&src_fp) else {
                    return;
                };
                let direct = rec.direct_addr == Some(from_norm);
                if direct {
                    guard.touch_direct(&src_fp, now);
                } else {
                    guard.record_candidate(&src_fp, from_norm);
                }
                (true, direct)
            };
            if !known {
                return;
            }
            let pong_transcript = rmd_transcript(RMD_PUNCH_PONG, our_fp, &src_fp, &tx_id);
            let Ok((our_scheme, our_sig)) = sign_pkcs8_with_scheme(our_key, &pong_transcript) else {
                return;
            };
            let Ok(pong) = encode_rmd_pong(our_fp, &src_fp, &tx_id, our_scheme, our_cert, &our_sig) else {
                return;
            };
            let dest = match_socket_family(from_norm, is_v4_socket);
            let _ = sock.send_to(&pong, dest).await;
            if !already_direct {
                send_ping(sock, is_v4_socket, our_fp, our_cert, our_key, &src_fp, from_norm, book, now).await;
            }
        }
        RmdPacket::Pong {
            src_fp,
            dst_fp,
            tx_id,
            scheme,
            cert_der,
            sig,
        } => {
            if &dst_fp != our_fp {
                return;
            }
            let Some(&(expected_fp, expected_addr, _)) = book.pending_tx.get(&tx_id) else {
                return;
            };
            if expected_fp != src_fp || normalize_addr(expected_addr) != from_norm {
                return;
            }
            let transcript = rmd_transcript(RMD_PUNCH_PONG, &src_fp, &dst_fp, &tx_id);
            if !verify_cert_signature(&cert_der, &src_fp, scheme, &sig, &transcript) {
                tracing::debug!(peer = %hex::encode(&src_fp[..4]), %from_norm, "dropped unauthenticated RMD pong");
                return;
            }
            book.pending_tx.remove(&tx_id);
            let changed = {
                let mut guard = peers.lock().unwrap();
                let was = guard.lookup_by_fp(&src_fp).and_then(|r| r.direct_addr);
                guard.set_direct_addr(&src_fp, Some(from_norm), now);
                was != Some(from_norm)
            };
            if changed {
                tracing::info!(peer = %hex::encode(&src_fp[..4]), addr = %from_norm, "upgraded relayed peer to direct UDP");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_ping(
    sock: &UdpSocket,
    is_v4_socket: bool,
    our_fp: &[u8; 32],
    our_cert: &[u8],
    our_key: &[u8],
    peer_fp: &[u8; 32],
    dest: SocketAddr,
    book: &mut PunchBook,
    now: Instant,
) {
    let mut tx_id = [0u8; 16];
    if getrandom::getrandom(&mut tx_id).is_err() {
        return;
    }
    let transcript = rmd_transcript(RMD_PUNCH_PING, our_fp, peer_fp, &tx_id);
    let Ok((scheme, sig)) = sign_pkcs8_with_scheme(our_key, &transcript) else {
        return;
    };
    let Ok(ping) = encode_rmd_ping(our_fp, peer_fp, &tx_id, scheme, our_cert, &sig) else {
        return;
    };
    book.pending_tx.insert(tx_id, (*peer_fp, dest, now));
    let _ = sock.send_to(&ping, match_socket_family(dest, is_v4_socket)).await;
}
