//! `MagicSocket`: a `quinn::AsyncUdpSocket` multiplexing direct UDP and RMR0 WAN relay traffic.

use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr, SocketAddrV6};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::Identity;
use crate::relay_wire::{
    DATA_HEADER_LEN, DemuxKind, MAX_RMR_PACKET, PeerTable, RmrPacket, auth_transcript,
    classify_datagram, encode_auth, encode_data_into, encode_hello, encode_keepalive,
    is_synthetic_relay_addr, parse_rmr,
};

const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const RECONNECT_BACKOFF: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WanRelay {
    pub addr: SocketAddr,
    pub token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayState {
    Connecting,
    Authenticated { observed: SocketAddr, ttl_secs: u32 },
    Error(String),
}

#[derive(Debug)]
struct RelayHandle {
    addr: SocketAddr,
    ctrl_tx: mpsc::Sender<Vec<u8>>,
    state_rx: watch::Receiver<RelayState>,
}

#[derive(Debug)]
pub struct MagicSocket {
    io: Arc<UdpSocket>,
    is_v4_socket: bool,
    report_ipv6_local_addr: bool,
    peers: Arc<Mutex<PeerTable>>,
    relay: Option<RelayHandle>,
}

impl MagicSocket {
    pub fn new(
        std_sock: std::net::UdpSocket,
        relay: Option<WanRelay>,
        identity: &Identity,
        report_ipv6_local_addr: bool,
    ) -> Result<Arc<Self>> {
        std_sock
            .set_nonblocking(true)
            .context("set UDP socket nonblocking")?;
        let io = Arc::new(UdpSocket::from_std(std_sock).context("wrap UDP socket in tokio")?);
        let is_v4_socket = io.local_addr()?.is_ipv4();
        let peers = Arc::new(Mutex::new(PeerTable::default()));

        let relay_handle = if let Some(relay_cfg) = relay {
            let (ctrl_tx, ctrl_rx) = mpsc::channel::<Vec<u8>>(64);
            let (state_tx, state_rx) = watch::channel(RelayState::Connecting);
            let cert_der = identity.cert.to_vec();
            let key_der = identity.key().secret_der().to_vec();
            let sock = io.clone();
            let target = relay_cfg.addr;
            let token = relay_cfg.token.unwrap_or_default().into_bytes();
            tokio::spawn(run_relay_loop(
                sock, target, cert_der, token, key_der, ctrl_rx, state_tx,
            ));
            Some(RelayHandle {
                addr: target,
                ctrl_tx,
                state_rx,
            })
        } else {
            None
        };

        Ok(Arc::new(Self {
            io,
            is_v4_socket,
            report_ipv6_local_addr,
            peers,
            relay: relay_handle,
        }))
    }

    pub fn register_peer(&self, fp: [u8; 32]) -> SocketAddr {
        self.peers.lock().unwrap().register(fp)
    }

    pub fn set_direct_addr(&self, fp: &[u8; 32], direct: Option<SocketAddr>) {
        self.peers.lock().unwrap().set_direct_addr(fp, direct);
    }

    pub async fn wait_authenticated(&self, timeout: Duration) -> Result<SocketAddr> {
        let Some(relay) = &self.relay else {
            bail!("relay is not configured on this MagicSocket");
        };
        let mut rx = relay.state_rx.clone();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match rx.borrow().clone() {
                RelayState::Authenticated { observed, .. } => return Ok(observed),
                RelayState::Error(msg) => bail!("relay authentication failed: {msg}"),
                RelayState::Connecting => {}
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                bail!("timed out authenticating with relay {}", relay.addr);
            }
            if tokio::time::timeout(remaining, rx.changed()).await.is_err() {
                bail!("timed out authenticating with relay {}", relay.addr);
            }
        }
    }
}

async fn run_relay_loop(
    sock: Arc<UdpSocket>,
    relay_addr: SocketAddr,
    cert_der: Vec<u8>,
    token: Vec<u8>,
    key_der: Vec<u8>,
    mut ctrl_rx: mpsc::Receiver<Vec<u8>>,
    state_tx: watch::Sender<RelayState>,
) {
    let hello = match encode_hello(&cert_der, &token) {
        Ok(p) => p,
        Err(e) => {
            let _ = state_tx.send(RelayState::Error(format!("encode HELLO: {e}")));
            return;
        }
    };

    'outer: loop {
        // Phase 1: HELLO -> CHALLENGE -> AUTH -> AUTH_OK
        let (observed, ttl_secs) = loop {
            if let Err(e) = sock.send_to(&hello, relay_addr).await {
                tracing::debug!(%relay_addr, error = %e, "relay HELLO send failed");
                tokio::time::sleep(RECONNECT_BACKOFF).await;
                continue;
            }
            let challenge_pkt = match wait_ctrl(&mut ctrl_rx, HANDSHAKE_TIMEOUT).await {
                Some(Some(raw)) => raw,
                Some(None) => return, // MagicSocket dropped
                None => {
                    tracing::debug!(%relay_addr, "relay CHALLENGE timed out, retrying");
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
            let sig =
                match crate::identity::sign_pkcs8(&key_der, &auth_transcript(&nonce, relay_addr)) {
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
            if let Err(e) = sock.send_to(&auth, relay_addr).await {
                tracing::debug!(%relay_addr, error = %e, "relay AUTH send failed");
                tokio::time::sleep(RECONNECT_BACKOFF).await;
                continue;
            }
            let auth_resp = match wait_ctrl(&mut ctrl_rx, HANDSHAKE_TIMEOUT).await {
                Some(Some(raw)) => raw,
                Some(None) => return,
                None => continue,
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

        let _ = state_tx.send(RelayState::Authenticated { observed, ttl_secs });
        let refresh_every = Duration::from_secs(((ttl_secs as u64).max(16) * 3) / 4);
        let mut last_reauth = Instant::now();
        let mut ka_tick = tokio::time::interval(KEEPALIVE_INTERVAL);
        ka_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ka_tick.tick().await;

        // Phase 2: Keepalive + periodic re-auth before TTL expiry.
        loop {
            tokio::select! {
                _ = ka_tick.tick() => {
                    let _ = sock.send_to(&encode_keepalive(), relay_addr).await;
                    if last_reauth.elapsed() >= refresh_every {
                        last_reauth = Instant::now();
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

/// Waits up to `timeout` for a control packet.
/// Returns `Some(Some(pkt))` on packet, `Some(None)` if closed, or `None` on timeout.
async fn wait_ctrl(
    ctrl_rx: &mut mpsc::Receiver<Vec<u8>>,
    timeout: Duration,
) -> Option<Option<Vec<u8>>> {
    tokio::time::timeout(timeout, ctrl_rx.recv()).await.ok()
}

type WritableFut = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

struct MagicUdpPoller {
    io: Arc<UdpSocket>,
    fut: Mutex<Option<WritableFut>>,
}

impl std::fmt::Debug for MagicUdpPoller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MagicUdpPoller").finish_non_exhaustive()
    }
}

impl UdpPoller for MagicUdpPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut guard = self.fut.lock().unwrap();
        if guard.is_none() {
            let io = self.io.clone();
            *guard = Some(Box::pin(async move { io.writable().await }));
        }
        let res = guard.as_mut().unwrap().as_mut().poll(cx);
        if res.is_ready() {
            *guard = None;
        }
        res
    }
}

impl AsyncUdpSocket for MagicSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(MagicUdpPoller {
            io: self.io.clone(),
            fut: Mutex::new(None),
        })
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        if is_synthetic_relay_addr(transmit.destination) {
            let (fp, direct) = {
                let guard = self.peers.lock().unwrap();
                match guard.lookup_by_addr(&transmit.destination) {
                    Some(rec) => (rec.fp, rec.direct_addr),
                    None => return Ok(()),
                }
            };
            if let Some(direct_addr) = direct {
                let dest = maybe_unmap_v4(direct_addr, self.is_v4_socket);
                return self.io.try_send_to(transmit.contents, dest).map(|_| ());
            }
            let Some(relay) = &self.relay else {
                return Ok(());
            };
            let mut pkt = [0u8; MAX_RMR_PACKET];
            let Ok(len) = encode_data_into(&fp, transmit.contents, &mut pkt) else {
                return Ok(());
            };
            return self.io.try_send_to(&pkt[..len], relay.addr).map(|_| ());
        }
        let dest = maybe_unmap_v4(transmit.destination, self.is_v4_socket);
        self.io.try_send_to(transmit.contents, dest).map(|_| ())
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let max_batch = bufs.len().min(meta.len());
        if max_batch == 0 {
            return Poll::Ready(Ok(0));
        }
        let mut count = 0usize;
        let mut scratch = [0u8; 2048];
        while count < max_batch {
            match self.io.try_recv_from(&mut scratch) {
                Ok((n, from)) => {
                    if let Some(recv) = self.demux_datagram(&scratch[..n], from, &mut bufs[count]) {
                        meta[count] = recv;
                        count += 1;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if count > 0 {
                        return Poll::Ready(Ok(count));
                    }
                    ready!(self.io.poll_recv_ready(cx))?;
                }
                Err(e) => {
                    if count > 0 {
                        return Poll::Ready(Ok(count));
                    }
                    return Poll::Ready(Err(e));
                }
            }
        }
        Poll::Ready(Ok(count))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        let addr = self.io.local_addr()?;
        if self.report_ipv6_local_addr
            && let SocketAddr::V4(v4) = addr
        {
            return Ok(SocketAddr::V6(SocketAddrV6::new(
                v4.ip().to_ipv6_mapped(),
                v4.port(),
                0,
                0,
            )));
        }
        Ok(addr)
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        true
    }
}

impl MagicSocket {
    fn demux_datagram(
        &self,
        pkt: &[u8],
        from: SocketAddr,
        dst: &mut IoSliceMut<'_>,
    ) -> Option<RecvMeta> {
        match classify_datagram(pkt) {
            DemuxKind::RmrData => {
                let relay = self.relay.as_ref()?;
                if !addrs_match(relay.addr, from) {
                    return None;
                }
                let mut src_fp = [0u8; 32];
                src_fp.copy_from_slice(&pkt[5..DATA_HEADER_LEN]);
                let payload = &pkt[DATA_HEADER_LEN..];
                if payload.len() > dst.len() {
                    return None;
                }
                let synthetic = self.peers.lock().unwrap().register(src_fp);
                dst[..payload.len()].copy_from_slice(payload);
                Some(RecvMeta {
                    addr: synthetic,
                    len: payload.len(),
                    stride: payload.len(),
                    ecn: None,
                    dst_ip: None,
                })
            }
            DemuxKind::RmrControl => {
                if let Some(relay) = &self.relay
                    && addrs_match(relay.addr, from)
                {
                    let _ = relay.ctrl_tx.try_send(pkt.to_vec());
                }
                None
            }
            DemuxKind::RmdProbe => {
                tracing::trace!(%from, len = pkt.len(), "ignoring reserved RMD packet");
                None
            }
            DemuxKind::Quic => {
                if pkt.len() > dst.len() {
                    return None;
                }
                dst[..pkt.len()].copy_from_slice(pkt);
                Some(RecvMeta {
                    addr: from,
                    len: pkt.len(),
                    stride: pkt.len(),
                    ecn: None,
                    dst_ip: None,
                })
            }
        }
    }
}

fn addrs_match(a: SocketAddr, b: SocketAddr) -> bool {
    normalize_addr(a) == normalize_addr(b)
}

fn normalize_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => SocketAddr::V6(v6),
        },
        other => other,
    }
}

fn maybe_unmap_v4(addr: SocketAddr, is_v4_socket: bool) -> SocketAddr {
    if is_v4_socket {
        normalize_addr(addr)
    } else {
        addr
    }
}
