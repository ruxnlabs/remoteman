//! `\0RMD` UDP hole-punching and direct-path liveness loop for `MagicSocket`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::peer_table::{PeerTable, normalize_addr};
use crate::relay_wire::{RmdPacket, encode_peer_addrs, encode_rmd_ping, encode_rmd_pong};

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
    }
}

pub async fn run_punch_loop(
    sock: Arc<UdpSocket>,
    our_fp: [u8; 32],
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
                        let _ = sock.send_to(&pkt, relay_addr).await;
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
                            send_ping(&sock, &our_fp, &peer_fp, cand, &mut book, now).await;
                        }
                    }
                    PunchEvent::RmdReceived { from, pkt } => {
                        handle_rmd(&sock, &our_fp, &peers, from, pkt, &mut book, now).await;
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
                            let _ = sock.send_to(&encode_peer_addrs(&fp, &[]), relay_addr).await;
                        }
                    } else if idle >= DIRECT_KEEPALIVE_AFTER {
                        send_ping(&sock, &our_fp, &fp, addr, &mut book, now).await;
                    }
                }
            }
        }
    }
}

async fn handle_rmd(
    sock: &UdpSocket,
    our_fp: &[u8; 32],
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
        } => {
            if &dst_fp != our_fp {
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
            let pong = encode_rmd_pong(our_fp, &src_fp, &tx_id);
            let _ = sock.send_to(&pong, from_norm).await;
            if !already_direct {
                send_ping(sock, our_fp, &src_fp, from_norm, book, now).await;
            }
        }
        RmdPacket::Pong {
            src_fp,
            dst_fp,
            tx_id,
        } => {
            if &dst_fp != our_fp {
                return;
            }
            let Some((expected_fp, expected_addr, _)) = book.pending_tx.remove(&tx_id) else {
                return;
            };
            if expected_fp != src_fp || normalize_addr(expected_addr) != from_norm {
                return;
            }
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

async fn send_ping(
    sock: &UdpSocket,
    our_fp: &[u8; 32],
    peer_fp: &[u8; 32],
    dest: SocketAddr,
    book: &mut PunchBook,
    now: Instant,
) {
    let mut tx_id = [0u8; 16];
    if getrandom::getrandom(&mut tx_id).is_err() {
        return;
    }
    book.pending_tx.insert(tx_id, (*peer_fp, dest, now));
    let ping = encode_rmd_ping(our_fp, peer_fp, &tx_id);
    let _ = sock.send_to(&ping, dest).await;
}
