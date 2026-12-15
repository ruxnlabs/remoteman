//! `MagicSocket`: a `quinn::AsyncUdpSocket` multiplexing direct UDP, RMR0 WAN relay, `\0RMD`
//! hole-punching, and TLS/TCP fallback traffic.

use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::{SocketAddr, SocketAddrV6};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::Identity;
use crate::identity::parse_fingerprint;
use crate::peer_table::{PeerTable, is_synthetic_relay_addr, normalize_addr};
use crate::punch::{PunchEvent, run_punch_loop};
use crate::relay_loop::run_relay_loop;
use crate::relay_tls::{DropOldestQueue, TlsInboundQueue};
use crate::relay_wire::{
    DATA_HEADER_LEN, DemuxKind, MAX_RMR_PACKET, MSG_DATA, RMR_MAGIC, RmrPacket, classify_datagram,
    encode_data_into, parse_rmd, parse_rmr,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WanRelay {
    pub addr: SocketAddr,
    pub token: Option<String>,
    pub tls_addr: Option<SocketAddr>,
    pub tls_server_name: Option<String>,
    pub tls_cert_fp: Option<String>,
    pub tls_only: bool,
}

impl WanRelay {
    pub fn udp(addr: SocketAddr, token: Option<String>) -> Self {
        Self {
            addr,
            token,
            tls_addr: None,
            tls_server_name: None,
            tls_cert_fp: None,
            tls_only: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayState {
    Connecting,
    Authenticated {
        observed: SocketAddr,
        ttl_secs: u32,
        via_tls: bool,
    },
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerPath {
    Unknown,
    DirectUdp(SocketAddr),
    RelayedUdp,
    RelayedTls,
}

#[derive(Debug)]
struct RelayHandle {
    addr: SocketAddr,
    ctrl_tx: mpsc::Sender<Vec<u8>>,
    punch_tx: mpsc::Sender<PunchEvent>,
    state_rx: watch::Receiver<RelayState>,
    shutdown_tx: watch::Sender<bool>,
    tls_out: DropOldestQueue,
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.tls_out.close();
    }
}

#[derive(Debug)]
pub struct MagicSocket {
    io: Arc<UdpSocket>,
    is_v4_socket: bool,
    report_ipv6_local_addr: bool,
    peers: Arc<Mutex<PeerTable>>,
    relay: Option<RelayHandle>,
    tls_out: DropOldestQueue,
    tls_in: TlsInboundQueue,
    active_tls: Arc<AtomicBool>,
    scratch: Mutex<Vec<u8>>,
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
        let tls_out = DropOldestQueue::default();
        let tls_in = TlsInboundQueue::default();
        let active_tls = Arc::new(AtomicBool::new(false));

        let relay_handle = if let Some(relay_cfg) = relay {
            let our_fp = parse_fingerprint(&identity.fingerprint)?;
            let (ctrl_tx, ctrl_rx) = mpsc::channel::<Vec<u8>>(64);
            let (punch_tx, punch_rx) = mpsc::channel::<PunchEvent>(128);
            let (state_tx, state_rx) = watch::channel(RelayState::Connecting);
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let (udp_active_tx, udp_active_rx) = watch::channel(false);

            let cert_der = identity.cert.to_vec();
            let key_der = identity.key().secret_der().to_vec();
            let target = relay_cfg.addr;

            tokio::spawn(run_punch_loop(
                io.clone(),
                is_v4_socket,
                our_fp,
                cert_der.clone(),
                key_der.clone(),
                target,
                peers.clone(),
                punch_rx,
                udp_active_rx,
            ));

            tokio::spawn(run_relay_loop(
                io.clone(),
                relay_cfg,
                cert_der,
                key_der,
                ctrl_rx,
                state_tx,
                udp_active_tx,
                tls_out.clone(),
                tls_in.clone(),
                active_tls.clone(),
                shutdown_rx,
            ));

            Some(RelayHandle {
                addr: target,
                ctrl_tx,
                punch_tx,
                state_rx,
                shutdown_tx,
                tls_out: tls_out.clone(),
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
            tls_out,
            tls_in,
            active_tls,
            scratch: Mutex::new(vec![0u8; 65536]),
        }))
    }

    pub fn register_peer(&self, fp: [u8; 32]) -> SocketAddr {
        let (synthetic, _) = self.peers.lock().unwrap().register(fp);
        if let Some(relay) = &self.relay {
            let _ = relay
                .punch_tx
                .try_send(PunchEvent::StartPunch { peer_fp: fp });
        }
        synthetic
    }

    pub fn peer_path(&self, fp: &[u8; 32]) -> PeerPath {
        let guard = self.peers.lock().unwrap();
        let Some(rec) = guard.lookup_by_fp(fp) else {
            return PeerPath::Unknown;
        };
        if let Some(direct) = rec.direct_addr {
            PeerPath::DirectUdp(direct)
        } else if self.active_tls.load(Ordering::Relaxed) {
            PeerPath::RelayedTls
        } else {
            PeerPath::RelayedUdp
        }
    }

    pub fn is_using_tls(&self) -> bool {
        self.active_tls.load(Ordering::Relaxed)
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
            if remaining.is_zero() || tokio::time::timeout(remaining, rx.changed()).await.is_err() {
                bail!("timed out authenticating with relay {}", relay.addr);
            }
        }
    }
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
                let dest = match_socket_family(direct_addr, self.is_v4_socket);
                return self.io.try_send_to(transmit.contents, dest).map(|_| ());
            }
            let Some(relay) = &self.relay else {
                return Ok(());
            };
            let mut pkt = [0u8; MAX_RMR_PACKET];
            let Ok(len) = encode_data_into(&fp, transmit.contents, &mut pkt) else {
                return Ok(());
            };
            if self.active_tls.load(Ordering::Relaxed) {
                self.tls_out.push(pkt[..len].to_vec());
                return Ok(());
            }
            let dest = match_socket_family(relay.addr, self.is_v4_socket);
            return self.io.try_send_to(&pkt[..len], dest).map(|_| ());
        }
        let dest = match_socket_family(transmit.destination, self.is_v4_socket);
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
        while count < max_batch {
            let Some(raw) = self.tls_in.try_pop() else {
                break;
            };
            if let Some(recv) = self.unwrap_rmr_data(&raw, &mut bufs[count]) {
                meta[count] = recv;
                count += 1;
            }
        }
        let mut scratch = self.scratch.lock().unwrap();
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
                    self.tls_in.register_waker(cx.waker());
                    while let Some(raw) = self.tls_in.try_pop() {
                        if let Some(recv) = self.unwrap_rmr_data(&raw, &mut bufs[count]) {
                            meta[count] = recv;
                            return Poll::Ready(Ok(1));
                        }
                    }
                    ready!(self.io.poll_recv_ready(cx))?;
                }
                // Transient per-datagram UDP errors (ICMP Port Unreachable -> WSAECONNRESET 10054,
                // or oversized datagram -> WSAEMSGSIZE 10040) must not kill the Quinn endpoint.
                Err(e)
                    if e.kind() == io::ErrorKind::ConnectionReset
                        || e.raw_os_error() == Some(10040) =>
                {
                    continue;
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
    fn unwrap_rmr_data(&self, pkt: &[u8], dst: &mut IoSliceMut<'_>) -> Option<RecvMeta> {
        if pkt.len() < DATA_HEADER_LEN || pkt[..4] != RMR_MAGIC || pkt[4] != MSG_DATA {
            return None;
        }
        let mut src_fp = [0u8; 32];
        src_fp.copy_from_slice(&pkt[5..DATA_HEADER_LEN]);
        let payload = &pkt[DATA_HEADER_LEN..];
        if payload.len() > dst.len() {
            return None;
        }
        let (synthetic, is_new) = self.peers.lock().unwrap().register(src_fp);
        if is_new && let Some(relay) = &self.relay {
            let _ = relay
                .punch_tx
                .try_send(PunchEvent::StartPunch { peer_fp: src_fp });
        }
        dst[..payload.len()].copy_from_slice(payload);
        Some(RecvMeta {
            addr: synthetic,
            len: payload.len(),
            stride: payload.len(),
            ecn: None,
            dst_ip: None,
        })
    }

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
                self.unwrap_rmr_data(pkt, dst)
            }
            DemuxKind::RmrControl => {
                if let Some(relay) = &self.relay
                    && addrs_match(relay.addr, from)
                {
                    if let Ok(RmrPacket::PeerAddrs { peer_fp, addrs }) = parse_rmr(pkt) {
                        let _ = relay
                            .punch_tx
                            .try_send(PunchEvent::PeerAddrs { peer_fp, addrs });
                    } else {
                        let _ = relay.ctrl_tx.try_send(pkt.to_vec());
                    }
                }
                None
            }
            DemuxKind::RmdProbe => {
                if let Some(relay) = &self.relay
                    && let Ok(parsed) = parse_rmd(pkt)
                {
                    let _ = relay
                        .punch_tx
                        .try_send(PunchEvent::RmdReceived { from, pkt: parsed });
                }
                None
            }
            DemuxKind::Quic => {
                if pkt.len() > dst.len() {
                    return None;
                }
                let addr = {
                    let mut guard = self.peers.lock().unwrap();
                    if let Some((synthetic, fp)) = guard.lookup_inbound_direct(from) {
                        guard.touch_direct(&fp, Instant::now());
                        synthetic
                    } else {
                        from
                    }
                };
                dst[..pkt.len()].copy_from_slice(pkt);
                Some(RecvMeta {
                    addr,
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

pub(crate) fn match_socket_family(addr: SocketAddr, is_v4_socket: bool) -> SocketAddr {
    if is_v4_socket {
        normalize_addr(addr)
    } else {
        match addr {
            SocketAddr::V4(v4) => {
                SocketAddr::V6(SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0))
            }
            SocketAddr::V6(_) => addr,
        }
    }
}
