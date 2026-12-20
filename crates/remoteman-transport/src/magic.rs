//! `MagicSocket`: a zero-lock-fast-path, ECN-preserving, GSO/GRO-capable `quinn::AsyncUdpSocket`
//! multiplexing direct UDP, RMR0 WAN relay, `\0RMD` hole-punching, and TLS/TCP fallback traffic.

use std::collections::VecDeque;
use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr, SocketAddrV6};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use quinn::udp::{RecvMeta, Transmit, UdpSocketState};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::io::Interest;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::Identity;
use crate::identity::parse_fingerprint;
use crate::peer_table::{OutgoingRoute, SharedPeerTable, is_synthetic_relay_addr, normalize_addr};
use crate::punch::{PunchEvent, run_punch_loop};
use crate::relay_loop::run_relay_loop;
use crate::relay_tls::{DropOldestQueue, TlsInboundQueue};
use crate::relay_wire::{
    DATA_HEADER_LEN, DemuxKind, MAX_RMR_PACKET, MSG_DATA, RMD_MAGIC, RMR_MAGIC, RmrPacket,
    classify_datagram, encode_data_into, parse_rmd, parse_rmr,
};

/// Matches Quinn's internal `MAX_TRANSMIT_SEGMENTS` cap so GSO batches stay bounded for
/// low-latency pacing while still amortizing syscall overhead by up to 10x.
const MAX_TRANSMIT_SEGMENTS: usize = 10;

/// Stack-allocated fallback batch used only when a caller passes receive slices smaller than
/// `MAX_RMR_PACKET` on a relay-enabled socket (never hit by Quinn endpoints).
const SMALL_BUF_BATCH: usize = 4;
const SMALL_BUF_CAPACITY: usize = 2048;

/// Cap on the rare overflow queue used if a single Linux GRO train from the relay server mixes
/// datagrams from multiple distinct peer fingerprints.
const MAX_OVERFLOW_PACKETS: usize = 64;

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
struct OverflowPacket {
    meta: RecvMeta,
    data: Vec<u8>,
}

#[derive(Debug)]
pub struct MagicSocket {
    io: Arc<UdpSocket>,
    udp_state: UdpSocketState,
    is_v4_socket: bool,
    report_ipv6_local_addr: bool,
    tls_enabled: bool,
    peers: Arc<SharedPeerTable>,
    relay: Option<RelayHandle>,
    tls_out: DropOldestQueue,
    tls_in: TlsInboundQueue,
    active_tls: Arc<AtomicBool>,
    has_overflow: AtomicBool,
    overflow: Mutex<VecDeque<OverflowPacket>>,
}

impl MagicSocket {
    pub fn new(
        std_sock: std::net::UdpSocket,
        relay: Option<WanRelay>,
        identity: &Identity,
        report_ipv6_local_addr: bool,
    ) -> Result<Arc<Self>> {
        let udp_state = UdpSocketState::new((&std_sock).into())
            .context("initialize quinn-udp socket state")?;
        let io = Arc::new(UdpSocket::from_std(std_sock).context("wrap UDP socket in tokio")?);
        let is_v4_socket = io.local_addr()?.is_ipv4();
        let tls_enabled = relay.as_ref().is_some_and(|r| r.tls_addr.is_some());
        let peers = Arc::new(SharedPeerTable::new());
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
            udp_state,
            is_v4_socket,
            report_ipv6_local_addr,
            tls_enabled,
            peers,
            relay: relay_handle,
            tls_out,
            tls_in,
            active_tls,
            has_overflow: AtomicBool::new(false),
            overflow: Mutex::new(VecDeque::new()),
        }))
    }

    pub fn register_peer(&self, fp: [u8; 32]) -> SocketAddr {
        let (synthetic, _) = self.peers.register(fp);
        if let Some(relay) = &self.relay {
            let _ = relay
                .punch_tx
                .try_send(PunchEvent::StartPunch { peer_fp: fp });
        }
        synthetic
    }

    pub fn peer_path(&self, fp: &[u8; 32]) -> PeerPath {
        let Some(direct) = self.peers.peer_direct_addr(fp) else {
            return PeerPath::Unknown;
        };
        if let Some(direct) = direct {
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
            let Some(route) = self.peers.resolve_outgoing(transmit.destination) else {
                return Ok(());
            };
            return match route {
                OutgoingRoute::Direct(direct_addr) => {
                    let dest = match_socket_family(direct_addr, self.is_v4_socket);
                    let direct_tx = Transmit {
                        destination: dest,
                        ecn: transmit.ecn,
                        contents: transmit.contents,
                        segment_size: transmit.segment_size,
                        src_ip: None,
                    };
                    self.send_direct_udp(&direct_tx)
                }
                OutgoingRoute::Relay(fp) => {
                    let Some(relay) = &self.relay else {
                        return Ok(());
                    };
                    self.send_relayed(&fp, relay.addr, transmit)
                }
            };
        }
        let dest = match_socket_family(transmit.destination, self.is_v4_socket);
        let direct_tx = Transmit {
            destination: dest,
            ecn: transmit.ecn,
            contents: transmit.contents,
            segment_size: transmit.segment_size,
            src_ip: normalize_src_ip(transmit.src_ip, dest),
        };
        self.send_direct_udp(&direct_tx)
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

        self.drain_overflow(bufs, meta, &mut count, max_batch);
        if self.tls_enabled {
            self.drain_tls_in(bufs, meta, &mut count, max_batch);
        }
        if count == max_batch {
            return Poll::Ready(Ok(count));
        }

        // Zero-copy fast path: Quinn sizes each slot to max_udp_payload_size * max_receive_segments
        // (>= 2400 B whenever a relay is configured), so UdpSocketState receives straight into
        // Quinn's buffers with native recvmsg_x / recvmmsg / GRO / ECN support.
        let can_recv_direct = self.relay.is_none()
            || bufs[count..max_batch]
                .iter()
                .all(|b| b.len() >= MAX_RMR_PACKET);

        loop {
            let recv_res = if can_recv_direct {
                self.recv_direct_batch(bufs, meta, &mut count, max_batch)
            } else {
                self.recv_small_buf_fallback(bufs, meta, &mut count, max_batch)
            };
            match recv_res {
                Ok(had_datagrams) => {
                    if count > 0 {
                        return Poll::Ready(Ok(count));
                    }
                    if !had_datagrams {
                        ready!(self.poll_wait_readable(cx, bufs, meta, &mut count, max_batch))?;
                        if count > 0 {
                            return Poll::Ready(Ok(count));
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if count > 0 {
                        return Poll::Ready(Ok(count));
                    }
                    ready!(self.poll_wait_readable(cx, bufs, meta, &mut count, max_batch))?;
                    if count > 0 {
                        return Poll::Ready(Ok(count));
                    }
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
        self.udp_state
            .max_gso_segments()
            .clamp(1, MAX_TRANSMIT_SEGMENTS)
    }

    fn max_receive_segments(&self) -> usize {
        let gro = self.udp_state.gro_segments().max(1);
        if self.relay.is_some() {
            // Ensure each Quinn receive slot holds at least 2 * max_udp_payload_size (>= 2400 B
            // even when EndpointConfig pins max_udp_payload_size=1200) so 1237 B RMR0 datagrams
            // land directly in Quinn's receive buffers without truncation or scratch-buffer copies.
            gro.max(2)
        } else {
            gro
        }
    }

    fn may_fragment(&self) -> bool {
        self.udp_state.may_fragment()
    }
}

impl MagicSocket {
    /// Sends a direct UDP `Transmit` (with native GSO and ECN) through `quinn_udp::UdpSocketState`.
    fn send_direct_udp(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let max_segs = self.udp_state.max_gso_segments().max(1);
        if let Some(seg_size) = transmit
            .segment_size
            .filter(|&s| s > 0 && s < transmit.contents.len())
            && (max_segs == 1 || transmit.contents.len().div_ceil(seg_size) > max_segs)
        {
            for (i, chunk) in transmit.contents.chunks(seg_size).enumerate() {
                let single = Transmit {
                    destination: transmit.destination,
                    ecn: transmit.ecn,
                    contents: chunk,
                    segment_size: None,
                    src_ip: transmit.src_ip,
                };
                match self.io.try_io(Interest::WRITABLE, || {
                    self.udp_state.send((&self.io).into(), &single)
                }) {
                    Ok(()) => {}
                    Err(e) if i > 0 && e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                    Err(e) => return Err(e),
                }
            }
            return Ok(());
        }
        self.io.try_io(Interest::WRITABLE, || {
            self.udp_state.send((&self.io).into(), transmit)
        })
    }

    /// Sends a `Transmit` to a relayed peer over RMR0 (UDP or TLS), splitting multi-segment GSO
    /// batches cleanly by `segment_size` using a stack-allocated framing buffer so `max_transmit_segments() > 1`
    /// never breaks relayed peers or violates the `<= MAX_RMR_PACKET` relay cap.
    fn send_relayed(
        &self,
        fp: &[u8; 32],
        relay_addr: SocketAddr,
        transmit: &Transmit<'_>,
    ) -> io::Result<()> {
        if transmit.contents.is_empty() {
            return Ok(());
        }
        let seg_size = transmit
            .segment_size
            .filter(|&s| s > 0 && s < transmit.contents.len())
            .unwrap_or(transmit.contents.len());
        let use_tls = self.active_tls.load(Ordering::Relaxed);
        let dest = match_socket_family(relay_addr, self.is_v4_socket);
        let mut pkt = [0u8; MAX_RMR_PACKET];
        for (i, chunk) in transmit.contents.chunks(seg_size).enumerate() {
            let Ok(len) = encode_data_into(fp, chunk, &mut pkt) else {
                continue;
            };
            if use_tls {
                self.tls_out.push(pkt[..len].to_vec());
            } else {
                // `try_send_to` keeps socket-level DSCP AF41 (`IP_TOS = 0x88`) on relayed UDP hops.
                match self.io.try_send_to(&pkt[..len], dest) {
                    Ok(_) => {}
                    Err(e) if i > 0 && e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    fn recv_direct_batch(
        &self,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
        count: &mut usize,
        max_batch: usize,
    ) -> io::Result<bool> {
        let start = *count;
        let received = self.io.try_io(Interest::READABLE, || {
            self.udp_state.recv(
                (&self.io).into(),
                &mut bufs[start..max_batch],
                &mut meta[start..max_batch],
            )
        })?;
        if received == 0 {
            return Ok(false);
        }
        let mut out = start;
        let mut batch_now: Option<Instant> = None;
        for i in start..(start + received) {
            let raw_meta = meta[i];
            if let Some(processed) =
                self.process_received_slot(&mut bufs[i], raw_meta, &mut batch_now)
            {
                if out != i {
                    let (left, right) = bufs.split_at_mut(i);
                    if processed.len > left[out].len() {
                        continue;
                    }
                    left[out][..processed.len].copy_from_slice(&right[0][..processed.len]);
                }
                meta[out] = processed;
                out += 1;
            }
        }
        *count = out;
        if *count < max_batch {
            self.drain_overflow(bufs, meta, count, max_batch);
        }
        Ok(true)
    }

    /// Fallback for direct callers passing receive buffers smaller than `MAX_RMR_PACKET` on a
    /// relay-enabled socket. Uses a stack-allocated batch (no shared global mutex or heap scratch).
    fn recv_small_buf_fallback(
        &self,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
        count: &mut usize,
        max_batch: usize,
    ) -> io::Result<bool> {
        let n_slots = (max_batch - *count).min(SMALL_BUF_BATCH);
        let mut stack = [[0u8; SMALL_BUF_CAPACITY]; SMALL_BUF_BATCH];
        let mut tmp_meta = [RecvMeta::default(); SMALL_BUF_BATCH];
        let received = {
            let mut tmp_ios: [IoSliceMut<'_>; SMALL_BUF_BATCH] =
                stack.each_mut().map(|slot| IoSliceMut::new(slot.as_mut_slice()));
            self.io.try_io(Interest::READABLE, || {
                self.udp_state.recv(
                    (&self.io).into(),
                    &mut tmp_ios[..n_slots],
                    &mut tmp_meta[..n_slots],
                )
            })?
        };
        if received == 0 {
            return Ok(false);
        }
        let mut batch_now: Option<Instant> = None;
        for i in 0..received {
            if let Some(processed) =
                self.process_received_slot(&mut stack[i], tmp_meta[i], &mut batch_now)
                && processed.len <= bufs[*count].len()
            {
                bufs[*count][..processed.len].copy_from_slice(&stack[i][..processed.len]);
                meta[*count] = processed;
                *count += 1;
                if *count == max_batch {
                    break;
                }
            }
        }
        if *count < max_batch {
            self.drain_overflow(bufs, meta, count, max_batch);
        }
        Ok(true)
    }

    fn process_received_slot(
        &self,
        buf: &mut [u8],
        raw_meta: RecvMeta,
        batch_now: &mut Option<Instant>,
    ) -> Option<RecvMeta> {
        if raw_meta.len == 0 || raw_meta.len > buf.len() {
            return None;
        }
        let stride = if raw_meta.stride == 0 {
            raw_meta.len
        } else {
            raw_meta.stride.min(raw_meta.len)
        };
        if raw_meta.len > stride {
            return self.process_gro_slot(buf, raw_meta, stride, batch_now);
        }

        let pkt = &buf[..raw_meta.len];
        match classify_datagram(pkt) {
            DemuxKind::Quic => {
                if let Some(synthetic) = self
                    .peers
                    .resolve_inbound_direct(raw_meta.addr, || {
                        *batch_now.get_or_insert_with(Instant::now)
                    })
                {
                    Some(RecvMeta {
                        addr: synthetic,
                        len: raw_meta.len,
                        stride: raw_meta.len,
                        ecn: raw_meta.ecn,
                        dst_ip: None,
                    })
                } else {
                    Some(RecvMeta {
                        addr: raw_meta.addr,
                        len: raw_meta.len,
                        stride: raw_meta.len,
                        ecn: raw_meta.ecn,
                        dst_ip: raw_meta.dst_ip,
                    })
                }
            }
            DemuxKind::RmrData => {
                let relay = self.relay.as_ref()?;
                if !addrs_match(relay.addr, raw_meta.addr) || raw_meta.len <= DATA_HEADER_LEN {
                    return None;
                }
                let synthetic = self.register_rmr_sender(pkt, relay)?;
                let payload_len = raw_meta.len - DATA_HEADER_LEN;
                buf.copy_within(DATA_HEADER_LEN..raw_meta.len, 0);
                Some(RecvMeta {
                    addr: synthetic,
                    len: payload_len,
                    stride: payload_len,
                    ecn: None,
                    dst_ip: None,
                })
            }
            DemuxKind::RmrControl => {
                self.dispatch_rmr_control(pkt, raw_meta.addr);
                None
            }
            DemuxKind::RmdProbe => {
                self.dispatch_rmd_probe(pkt, raw_meta.addr);
                None
            }
        }
    }

    fn process_gro_slot(
        &self,
        buf: &mut [u8],
        raw_meta: RecvMeta,
        stride: usize,
        batch_now: &mut Option<Instant>,
    ) -> Option<RecvMeta> {
        if let Some(relay) = self
            .relay
            .as_ref()
            .filter(|r| addrs_match(r.addr, raw_meta.addr))
        {
            let mut primary_addr: Option<SocketAddr> = None;
            let mut primary_stride = 0usize;
            let mut primary_closed = false;
            let mut write_pos = 0usize;
            let mut seg_start = 0usize;

            while seg_start < raw_meta.len {
                let seg_end = (seg_start + stride).min(raw_meta.len);
                let seg = &buf[seg_start..seg_end];
                match classify_datagram(seg) {
                    DemuxKind::RmrData => {
                        if seg.len() > DATA_HEADER_LEN
                            && let Some(synthetic) = self.register_rmr_sender(seg, relay)
                        {
                            let payload_start = seg_start + DATA_HEADER_LEN;
                            let payload_len = seg_end - payload_start;
                            if primary_addr.is_none() {
                                primary_addr = Some(synthetic);
                                primary_stride = payload_len;
                                buf.copy_within(payload_start..seg_end, 0);
                                write_pos = payload_len;
                            } else if primary_addr == Some(synthetic)
                                && !primary_closed
                                && payload_len <= primary_stride
                            {
                                buf.copy_within(payload_start..seg_end, write_pos);
                                write_pos += payload_len;
                                if payload_len < primary_stride {
                                    primary_closed = true;
                                }
                            } else {
                                self.push_overflow(
                                    RecvMeta {
                                        addr: synthetic,
                                        len: payload_len,
                                        stride: payload_len,
                                        ecn: None,
                                        dst_ip: None,
                                    },
                                    &buf[payload_start..seg_end],
                                );
                            }
                        }
                    }
                    DemuxKind::RmrControl => self.dispatch_rmr_control(seg, raw_meta.addr),
                    DemuxKind::RmdProbe => self.dispatch_rmd_probe(seg, raw_meta.addr),
                    DemuxKind::Quic => {
                        self.push_overflow(
                            RecvMeta {
                                addr: raw_meta.addr,
                                len: seg.len(),
                                stride: seg.len(),
                                ecn: raw_meta.ecn,
                                dst_ip: raw_meta.dst_ip,
                            },
                            seg,
                        );
                    }
                }
                seg_start = seg_end;
            }
            return primary_addr.filter(|_| write_pos > 0).map(|addr| RecvMeta {
                addr,
                len: write_pos,
                stride: primary_stride.min(write_pos),
                ecn: None,
                dst_ip: None,
            });
        }

        // Direct (non-relay) GRO train: resolve peer once and keep zero-copy whenever all
        // coalesced segments are QUIC packets (99.999% of direct streaming bursts).
        let (addr, dst_ip) = match self
            .peers
            .resolve_inbound_direct(raw_meta.addr, || {
                *batch_now.get_or_insert_with(Instant::now)
            })
        {
            Some(synthetic) => (synthetic, None),
            None => (raw_meta.addr, raw_meta.dst_ip),
        };

        let all_quic = buf[..raw_meta.len]
            .chunks(stride)
            .all(|seg| !seg.starts_with(&RMD_MAGIC) && !seg.starts_with(&RMR_MAGIC));
        if all_quic {
            return Some(RecvMeta {
                addr,
                len: raw_meta.len,
                stride,
                ecn: raw_meta.ecn,
                dst_ip,
            });
        }

        let mut write_pos = 0usize;
        let mut seg_start = 0usize;
        while seg_start < raw_meta.len {
            let seg_end = (seg_start + stride).min(raw_meta.len);
            let seg = &buf[seg_start..seg_end];
            match classify_datagram(seg) {
                DemuxKind::Quic => {
                    let seg_len = seg_end - seg_start;
                    if write_pos != seg_start {
                        buf.copy_within(seg_start..seg_end, write_pos);
                    }
                    write_pos += seg_len;
                }
                DemuxKind::RmdProbe => self.dispatch_rmd_probe(seg, raw_meta.addr),
                DemuxKind::RmrControl => self.dispatch_rmr_control(seg, raw_meta.addr),
                DemuxKind::RmrData => {}
            }
            seg_start = seg_end;
        }
        if write_pos == 0 {
            return None;
        }
        Some(RecvMeta {
            addr,
            len: write_pos,
            stride: stride.min(write_pos),
            ecn: raw_meta.ecn,
            dst_ip,
        })
    }

    fn register_rmr_sender(&self, pkt: &[u8], relay: &RelayHandle) -> Option<SocketAddr> {
        if pkt.len() < DATA_HEADER_LEN || pkt[..4] != RMR_MAGIC || pkt[4] != MSG_DATA {
            return None;
        }
        let mut src_fp = [0u8; 32];
        src_fp.copy_from_slice(&pkt[5..DATA_HEADER_LEN]);
        let (synthetic, is_new) = self.peers.register(src_fp);
        if is_new {
            let _ = relay
                .punch_tx
                .try_send(PunchEvent::StartPunch { peer_fp: src_fp });
        }
        Some(synthetic)
    }

    fn dispatch_rmr_control(&self, pkt: &[u8], from: SocketAddr) {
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
    }

    fn dispatch_rmd_probe(&self, pkt: &[u8], from: SocketAddr) {
        if let Some(relay) = &self.relay
            && let Ok(parsed) = parse_rmd(pkt)
        {
            let _ = relay
                .punch_tx
                .try_send(PunchEvent::RmdReceived { from, pkt: parsed });
        }
    }

    fn unwrap_rmr_data_copy(&self, pkt: &[u8], dst: &mut IoSliceMut<'_>) -> Option<RecvMeta> {
        if pkt.len() <= DATA_HEADER_LEN || pkt[..4] != RMR_MAGIC || pkt[4] != MSG_DATA {
            return None;
        }
        let payload = &pkt[DATA_HEADER_LEN..];
        if payload.len() > dst.len() {
            return None;
        }
        let mut src_fp = [0u8; 32];
        src_fp.copy_from_slice(&pkt[5..DATA_HEADER_LEN]);
        let (synthetic, is_new) = self.peers.register(src_fp);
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

    fn poll_wait_readable(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
        count: &mut usize,
        max_batch: usize,
    ) -> Poll<io::Result<()>> {
        if self.tls_enabled {
            self.tls_in.register_waker(cx.waker());
            self.drain_tls_in(bufs, meta, count, max_batch);
            if *count > 0 {
                return Poll::Ready(Ok(()));
            }
        }
        self.io.poll_recv_ready(cx)
    }

    fn drain_tls_in(
        &self,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
        count: &mut usize,
        max_batch: usize,
    ) {
        while *count < max_batch {
            let Some(raw) = self.tls_in.try_pop() else {
                break;
            };
            if let Some(recv) = self.unwrap_rmr_data_copy(&raw, &mut bufs[*count]) {
                meta[*count] = recv;
                *count += 1;
            }
        }
    }

    fn push_overflow(&self, meta: RecvMeta, payload: &[u8]) {
        let mut guard = self.overflow.lock().unwrap();
        if guard.len() >= MAX_OVERFLOW_PACKETS {
            guard.pop_front();
        }
        guard.push_back(OverflowPacket {
            meta,
            data: payload.to_vec(),
        });
        self.has_overflow.store(true, Ordering::Release);
    }

    fn drain_overflow(
        &self,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
        count: &mut usize,
        max_batch: usize,
    ) {
        if !self.has_overflow.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.overflow.lock().unwrap();
        while *count < max_batch {
            let Some(item) = guard.pop_front() else {
                break;
            };
            if item.data.len() <= bufs[*count].len() {
                bufs[*count][..item.data.len()].copy_from_slice(&item.data);
                meta[*count] = item.meta;
                *count += 1;
            }
        }
        if guard.is_empty() {
            self.has_overflow.store(false, Ordering::Release);
        }
    }
}

fn addrs_match(a: SocketAddr, b: SocketAddr) -> bool {
    normalize_addr(a) == normalize_addr(b)
}

fn normalize_src_ip(src_ip: Option<IpAddr>, dest: SocketAddr) -> Option<IpAddr> {
    let ip = src_ip?;
    match (ip, dest) {
        (IpAddr::V4(_), SocketAddr::V4(_)) => Some(ip),
        (IpAddr::V6(v6), SocketAddr::V4(_)) => v6.to_ipv4_mapped().map(IpAddr::V4),
        (IpAddr::V4(_), SocketAddr::V6(d6)) if d6.ip().to_ipv4_mapped().is_some() => Some(ip),
        (IpAddr::V6(_), SocketAddr::V6(_)) => Some(ip),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::net::UdpSocket as StdUdpSocket;

    use quinn::udp::EcnCodepoint;

    use super::*;
    use crate::relay_wire::encode_rmd_ping;

    async fn send_via_magic(magic: &Arc<MagicSocket>, tx: &Transmit<'_>) {
        let mut poller = Arc::clone(magic).create_io_poller();
        loop {
            match magic.try_send(tx) {
                Ok(()) => return,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    poll_fn(|cx| poller.as_mut().poll_writable(cx))
                        .await
                        .expect("poll_writable failed");
                }
                Err(e) => panic!("try_send failed: {e}"),
            }
        }
    }

    async fn recv_one_batch(
        magic: &MagicSocket,
        slot_len: usize,
        batch_len: usize,
    ) -> Vec<(RecvMeta, Vec<u8>)> {
        let mut storage = vec![vec![0u8; slot_len]; batch_len];
        let mut metas = vec![RecvMeta::default(); batch_len];
        let n = tokio::time::timeout(
            Duration::from_secs(2),
            poll_fn(|cx| {
                let mut ios: Vec<IoSliceMut<'_>> = storage
                    .iter_mut()
                    .map(|b| IoSliceMut::new(b.as_mut_slice()))
                    .collect();
                magic.poll_recv(cx, &mut ios, &mut metas)
            }),
        )
        .await
        .expect("timed out waiting for MagicSocket::poll_recv")
        .expect("poll_recv failed");
        (0..n)
            .map(|i| (metas[i], storage[i][..metas[i].len].to_vec()))
            .collect()
    }

    #[tokio::test]
    async fn magic_socket_exposes_udp_state_capabilities() {
        let id = Identity::generate().unwrap();
        let sock_direct = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let magic_direct = MagicSocket::new(sock_direct, None, &id, false).unwrap();

        assert!(
            (1..=MAX_TRANSMIT_SEGMENTS).contains(&magic_direct.max_transmit_segments()),
            "max_transmit_segments out of bounds: {}",
            magic_direct.max_transmit_segments()
        );
        assert!(magic_direct.max_receive_segments() >= 1);
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        assert!(
            !magic_direct.may_fragment(),
            "DONTFRAG/PMTUDISC should disable IP fragmentation on direct MagicSocket"
        );

        let relay_sock = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay_sock.local_addr().unwrap();
        let sock_relayed = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let magic_relayed =
            MagicSocket::new(sock_relayed, Some(WanRelay::udp(relay_addr, None)), &id, false)
                .unwrap();
        assert!(
            magic_relayed.max_receive_segments() >= 2,
            "relayed MagicSocket must guarantee >= 2400 B Quinn slots for zero-copy RMR0 recv"
        );
    }

    #[tokio::test]
    async fn relayed_peer_splits_multi_segment_gso_transmit_into_rmr_datagrams() {
        let relay_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay_udp.local_addr().unwrap();

        let id = Identity::generate().unwrap();
        let std_sock = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let magic =
            MagicSocket::new(std_sock, Some(WanRelay::udp(relay_addr, None)), &id, false).unwrap();

        let peer_fp = [0xABu8; 32];
        let synthetic = magic.register_peer(peer_fp);

        // Build a 4-segment GSO Transmit (3 * 300 B + 111 B tail = 1011 B).
        let mut payload = Vec::with_capacity(1011);
        payload.extend(std::iter::repeat_n(0xA1u8, 300));
        payload.extend(std::iter::repeat_n(0xB2u8, 300));
        payload.extend(std::iter::repeat_n(0xC3u8, 300));
        payload.extend(std::iter::repeat_n(0xD4u8, 111));

        let tx = Transmit {
            destination: synthetic,
            ecn: Some(EcnCodepoint::Ect0),
            contents: &payload,
            segment_size: Some(300),
            src_ip: None,
        };
        send_via_magic(&magic, &tx).await;

        // Collect all 4 RMR0 DATA packets at the mock relay (skipping background HELLO packets).
        let mut got = Vec::new();
        let mut buf = [0u8; 2048];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while got.len() < 4 {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            let (n, _) = tokio::time::timeout(rem, relay_udp.recv_from(&mut buf))
                .await
                .expect("timed out receiving split relayed datagrams")
                .unwrap();
            assert!(n <= MAX_RMR_PACKET);
            if let Ok(RmrPacket::Data {
                peer_fp: dst_fp,
                payload: seg,
            }) = parse_rmr(&buf[..n])
            {
                assert_eq!(dst_fp, peer_fp);
                got.push(seg.to_vec());
            }
        }
        assert_eq!(got.len(), 4);
        assert_eq!(got[0], vec![0xA1u8; 300]);
        assert_eq!(got[1], vec![0xB2u8; 300]);
        assert_eq!(got[2], vec![0xC3u8; 300]);
        assert_eq!(got[3], vec![0xD4u8; 111]);

        // Also verify TLS relay path splits multi-segment GSO cleanly into individual RMR0 frames.
        magic.active_tls.store(true, Ordering::Relaxed);
        send_via_magic(&magic, &tx).await;
        let mut tls_got = Vec::new();
        for _ in 0..4 {
            let frame = tokio::time::timeout(Duration::from_secs(1), magic.tls_out.pop())
                .await
                .unwrap()
                .unwrap();
            match parse_rmr(&frame).unwrap() {
                RmrPacket::Data {
                    peer_fp: dst_fp,
                    payload: seg,
                } => {
                    assert_eq!(dst_fp, peer_fp);
                    tls_got.push(seg.to_vec());
                }
                other => panic!("unexpected TLS frame: {other:?}"),
            }
        }
        assert_eq!(tls_got, got);
    }

    #[tokio::test]
    async fn direct_udp_preserves_ecn_gso_and_demuxes_rmd_zero_copy() {
        let id_a = Identity::generate().unwrap();
        let id_b = Identity::generate().unwrap();
        let fp_a = parse_fingerprint(&id_a.fingerprint).unwrap();
        let fp_b = parse_fingerprint(&id_b.fingerprint).unwrap();

        let sock_a = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let addr_a = sock_a.local_addr().unwrap();
        let sock_b = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let addr_b = sock_b.local_addr().unwrap();

        let magic_a = MagicSocket::new(sock_a, None, &id_a, true).unwrap();
        let magic_b = MagicSocket::new(sock_b, None, &id_b, true).unwrap();

        let syn_b_on_a = magic_a.register_peer(fp_b);
        let syn_a_on_b = magic_b.register_peer(fp_a);

        // Promote both peers to DirectUdp (populates lock-free FastDirectCache).
        let now = Instant::now();
        assert!(magic_a.peers.set_direct_addr(&fp_b, Some(addr_b), now));
        assert!(magic_b.peers.set_direct_addr(&fp_a, Some(addr_a), now));
        assert_eq!(magic_a.peer_path(&fp_b), PeerPath::DirectUdp(addr_b));
        assert_eq!(magic_b.peer_path(&fp_a), PeerPath::DirectUdp(addr_a));

        // 1. Send a 3-segment GSO batch with ECT(0) from A -> B over DirectUdp.
        let mut gso_payload = Vec::with_capacity(1050);
        // QUIC short-header-like leading byte 0x40 ensures DemuxKind::Quic.
        for (len, fill) in [(400, 0x41u8), (400, 0x42u8), (250, 0x43u8)] {
            gso_payload.push(0x40);
            gso_payload.extend(std::iter::repeat_n(fill, len - 1));
        }
        send_via_magic(
            &magic_a,
            &Transmit {
                destination: syn_b_on_a,
                ecn: Some(EcnCodepoint::Ect0),
                contents: &gso_payload,
                segment_size: Some(400),
                src_ip: None,
            },
        )
        .await;

        let mut received_segments = Vec::new();
        let mut saw_ect0 = false;
        while received_segments.len() < 3 {
            let batch = recv_one_batch(&magic_b, 4096, 8).await;
            for (m, data) in batch {
                assert_eq!(m.addr, syn_a_on_b);
                assert_eq!(m.dst_ip, None);
                if m.ecn == Some(EcnCodepoint::Ect0) {
                    saw_ect0 = true;
                }
                let stride = m.stride.max(1);
                for chunk in data.chunks(stride) {
                    received_segments.push(chunk.to_vec());
                }
            }
        }
        assert_eq!(received_segments.len(), 3);
        assert_eq!(received_segments[0].len(), 400);
        assert_eq!(received_segments[0][1], 0x41);
        assert_eq!(received_segments[1].len(), 400);
        assert_eq!(received_segments[1][1], 0x42);
        assert_eq!(received_segments[2].len(), 250);
        assert_eq!(received_segments[2][1], 0x43);
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        assert!(
            saw_ect0,
            "ECT(0) codepoint must propagate end-to-end across DirectUdp MagicSocket"
        );

        // 2. Send an ECN CE-marked packet preceded by an RMD0 probe so we verify both:
        //    - RMD0 probe is filtered out before Quinn sees it, and
        //    - ECN CE congestion mark propagates intact into RecvMeta.ecn!
        let rmd_probe =
            encode_rmd_ping(&fp_a, &fp_b, &[0x99u8; 16], 0x0807, &[0x11; 16], &[0x22; 16])
                .unwrap();
        magic_a.io.send_to(&rmd_probe, addr_b).await.unwrap();

        let ce_pkt = vec![0x40u8, 0xCE, 0xCE, 0xCE];
        send_via_magic(
            &magic_a,
            &Transmit {
                destination: syn_b_on_a,
                ecn: Some(EcnCodepoint::Ce),
                contents: &ce_pkt,
                segment_size: None,
                src_ip: None,
            },
        )
        .await;

        let batch = recv_one_batch(&magic_b, 2400, 8).await;
        assert_eq!(batch.len(), 1, "RMD0 probe must be demuxed out cleanly");
        assert_eq!(batch[0].0.addr, syn_a_on_b);
        assert_eq!(batch[0].1, ce_pkt);
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        assert_eq!(
            batch[0].0.ecn,
            Some(EcnCodepoint::Ce),
            "ECN CE mark must propagate into GamingCc via RecvMeta.ecn"
        );
    }

    #[tokio::test]
    async fn gro_slot_demux_preserves_direct_ecn_and_compacts_rmr_and_mixed_rmd() {
        let relay_addr: SocketAddr = "198.51.100.99:7791".parse().unwrap();
        let id = Identity::generate().unwrap();
        let std_sock = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let magic =
            MagicSocket::new(std_sock, Some(WanRelay::udp(relay_addr, None)), &id, false).unwrap();

        let fp1 = [0x11u8; 32];
        let fp2 = [0x22u8; 32];
        let direct1: SocketAddr = "203.0.113.5:55555".parse().unwrap();
        let syn1 = magic.register_peer(fp1);
        magic.peers.set_direct_addr(&fp1, Some(direct1), Instant::now());

        // Case 1: Pure direct QUIC GRO train (3 segments: 400 + 400 + 300 = 1100 B) with CE mark.
        let mut gro_quic = vec![0x45u8; 1100];
        let mut now_cache = None;
        let out = magic
            .process_received_slot(
                &mut gro_quic,
                RecvMeta {
                    addr: direct1,
                    len: 1100,
                    stride: 400,
                    ecn: Some(EcnCodepoint::Ce),
                    dst_ip: Some("127.0.0.1".parse().unwrap()),
                },
                &mut now_cache,
            )
            .unwrap();
        assert_eq!(out.addr, syn1);
        assert_eq!(out.len, 1100);
        assert_eq!(out.stride, 400);
        assert_eq!(out.ecn, Some(EcnCodepoint::Ce));
        assert_eq!(out.dst_ip, None);

        // Case 2: Relayed RMR0 DATA GRO train from same peer (2 * 400 B + 200 B payload).
        let stride = DATA_HEADER_LEN + 400;
        let mut gro_rmr = Vec::new();
        let mut frame = [0u8; MAX_RMR_PACKET];
        for (len, fill) in [(400, 0x11u8), (400, 0x22u8), (200, 0x33u8)] {
            let n = encode_data_into(&fp1, &vec![fill; len], &mut frame).unwrap();
            gro_rmr.extend_from_slice(&frame[..n]);
        }
        let total_len = gro_rmr.len();
        let out = magic
            .process_received_slot(
                &mut gro_rmr,
                RecvMeta {
                    addr: relay_addr,
                    len: total_len,
                    stride,
                    ecn: Some(EcnCodepoint::Ect0),
                    dst_ip: None,
                },
                &mut now_cache,
            )
            .unwrap();
        assert_eq!(out.addr, syn1);
        assert_eq!(out.len, 1000);
        assert_eq!(out.stride, 400);
        assert_eq!(out.ecn, None);
        assert_eq!(&gro_rmr[0..400], &vec![0x11u8; 400][..]);
        assert_eq!(&gro_rmr[400..800], &vec![0x22u8; 400][..]);
        assert_eq!(&gro_rmr[800..1000], &vec![0x33u8; 200][..]);

        // Case 3: Relayed RMR0 DATA GRO train mixing two distinct peer fingerprints ->
        // peer 1 stays in-place, peer 2 is queued to overflow without packet loss.
        let syn2 = magic.register_peer(fp2);
        let mut gro_mixed = Vec::new();
        let n1 = encode_data_into(&fp1, &vec![0x55u8; 400], &mut frame).unwrap();
        gro_mixed.extend_from_slice(&frame[..n1]);
        let n2 = encode_data_into(&fp2, &vec![0x66u8; 400], &mut frame).unwrap();
        gro_mixed.extend_from_slice(&frame[..n2]);
        let mixed_len = gro_mixed.len();
        let out = magic
            .process_received_slot(
                &mut gro_mixed,
                RecvMeta {
                    addr: relay_addr,
                    len: mixed_len,
                    stride,
                    ecn: None,
                    dst_ip: None,
                },
                &mut now_cache,
            )
            .unwrap();
        assert_eq!(out.addr, syn1);
        assert_eq!(out.len, 400);
        assert_eq!(&gro_mixed[..400], &vec![0x55u8; 400][..]);
        let mut overflow_buf = vec![0u8; 1024];
        let mut overflow_ios = [IoSliceMut::new(&mut overflow_buf)];
        let mut overflow_meta = [RecvMeta::default()];
        let mut cnt = 0usize;
        magic.drain_overflow(&mut overflow_ios, &mut overflow_meta, &mut cnt, 1);
        assert_eq!(cnt, 1);
        assert_eq!(overflow_meta[0].addr, syn2);
        assert_eq!(&overflow_buf[..overflow_meta[0].len], &vec![0x66u8; 400][..]);

        // Case 4: Direct QUIC GRO train with a trailing RMD0 probe coalesced on the end.
        let rmd = encode_rmd_ping(&fp1, &fp2, &[0x77u8; 16], 0x0807, &[0xAA; 16], &[0xBB; 16])
            .unwrap();
        assert!(rmd.len() < 400);
        let mut gro_with_rmd = vec![0x44u8; 400];
        gro_with_rmd.extend_from_slice(&rmd);
        let combined_len = gro_with_rmd.len();
        let out = magic
            .process_received_slot(
                &mut gro_with_rmd,
                RecvMeta {
                    addr: direct1,
                    len: combined_len,
                    stride: 400,
                    ecn: Some(EcnCodepoint::Ect0),
                    dst_ip: None,
                },
                &mut now_cache,
            )
            .unwrap();
        assert_eq!(out.addr, syn1);
        assert_eq!(out.len, 400);
        assert_eq!(out.stride, 400);
        assert_eq!(out.ecn, Some(EcnCodepoint::Ect0));
        assert_eq!(&gro_with_rmd[..400], &vec![0x44u8; 400][..]);
    }

    #[tokio::test]
    async fn small_recv_slice_fallback_delivers_full_1200b_rmr_datagram_without_truncation() {
        let relay_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay_udp.local_addr().unwrap();

        let id = Identity::generate().unwrap();
        let std_sock = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let magic_addr = std_sock.local_addr().unwrap();
        let magic =
            MagicSocket::new(std_sock, Some(WanRelay::udp(relay_addr, None)), &id, false).unwrap();

        let src_fp = [0x5Au8; 32];
        let payload: Vec<u8> = (0..1200usize).map(|i| (i & 0xff) as u8).collect();
        let mut wire = [0u8; MAX_RMR_PACKET];
        let wire_len = encode_data_into(&src_fp, &payload, &mut wire).unwrap();
        assert_eq!(wire_len, DATA_HEADER_LEN + 1200);
        relay_udp.send_to(&wire[..wire_len], magic_addr).await.unwrap();

        // Caller provides only 1200-byte receive slices (< MAX_RMR_PACKET): fallback must receive
        // the full 1237-byte RMR0 datagram, strip the 37-byte header, and deliver all 1200 bytes.
        let batch = recv_one_batch(&magic, 1200, 4).await;
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].0.len, 1200);
        assert_eq!(batch[0].0.stride, 1200);
        assert_eq!(batch[0].0.ecn, None);
        assert_eq!(batch[0].1, payload);
    }

    #[tokio::test]
    async fn tls_inbound_wakes_and_drains_from_wait_readable_and_poll_recv() {
        use std::sync::atomic::AtomicUsize;
        use std::task::{Wake, Waker};

        struct CountWaker(AtomicUsize);
        impl Wake for CountWaker {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let relay_udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay_udp.local_addr().unwrap();
        let tls_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_addr = tls_listener.local_addr().unwrap();

        let id = Identity::generate().unwrap();
        let std_sock = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let relay = WanRelay {
            addr: relay_addr,
            token: None,
            tls_addr: Some(tls_addr),
            tls_server_name: None,
            tls_cert_fp: None,
            tls_only: true,
        };
        let magic = MagicSocket::new(std_sock, Some(relay), &id, false).unwrap();

        let src_fp = [0x7Bu8; 32];
        let expected_syn = magic.register_peer(src_fp);

        // Clear Tokio's optimistic initial READABLE readiness on the idle UDP socket.
        let mut storage = [vec![0u8; 2400]];
        let mut metas = [RecvMeta::default()];
        {
            let mut ios = [IoSliceMut::new(&mut storage[0])];
            let mut count = 0;
            let err = magic
                .recv_direct_batch(&mut ios, &mut metas, &mut count, 1)
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        }

        // Verify `poll_wait_readable` (shared by both `Ok(false)` and `WouldBlock` arms)
        // registers the waker on `tls_in` before awaiting UDP readability, and drains TLS data
        // without blocking on UDP.
        let wake_counter = Arc::new(CountWaker(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wake_counter));
        let mut cx = Context::from_waker(&waker);
        {
            let mut ios = [IoSliceMut::new(&mut storage[0])];
            let mut count = 0;
            assert!(
                magic
                    .poll_wait_readable(&mut cx, &mut ios, &mut metas, &mut count, 1)
                    .is_pending()
            );
            assert_eq!(count, 0);
        }

        let payload1 = b"\x40tls-wake-direct".to_vec();
        let mut wire = [0u8; MAX_RMR_PACKET];
        let wire_len = encode_data_into(&src_fp, &payload1, &mut wire).unwrap();
        magic.tls_in.push(wire[..wire_len].to_vec());
        assert_eq!(
            wake_counter.0.load(Ordering::SeqCst),
            1,
            "pushing TLS datagram must wake waker registered in poll_wait_readable"
        );

        {
            let mut ios = [IoSliceMut::new(&mut storage[0])];
            let mut count = 0;
            assert!(matches!(
                magic.poll_wait_readable(&mut cx, &mut ios, &mut metas, &mut count, 1),
                Poll::Ready(Ok(()))
            ));
            assert_eq!(count, 1);
            assert_eq!(metas[0].addr, expected_syn);
            assert_eq!(&storage[0][..metas[0].len], payload1.as_slice());
        }

        // Also verify end-to-end `poll_recv` wakes up from a TLS datagram while UDP stays idle.
        let magic_rx = Arc::clone(&magic);
        let recv_task = tokio::spawn(async move { recv_one_batch(&magic_rx, 2400, 4).await });
        tokio::time::sleep(Duration::from_millis(10)).await;

        let payload2 = b"\x40tls-wake-poll-recv".to_vec();
        let wire_len2 = encode_data_into(&src_fp, &payload2, &mut wire).unwrap();
        magic.tls_in.push(wire[..wire_len2].to_vec());

        let batch = recv_task.await.unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].0.addr, expected_syn);
        assert_eq!(batch[0].1, payload2);
    }
}
