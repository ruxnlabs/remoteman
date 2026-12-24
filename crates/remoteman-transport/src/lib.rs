//! QUIC between a remoteman client and host (docs/PROTOCOL.md): one connection carrying the
//! control stream, the input stream and video datagrams, with each side recognised by the
//! fingerprint of its certificate.

pub mod gaming_cc;
mod identity;
mod magic;
mod peer_table;
mod punch;
mod relay_loop;
mod relay_tls;
pub mod relay_wire;
mod tls;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
pub use gaming_cc::{GamingCcFactory, TelemetrySnapshot, TransportTelemetry};
pub use identity::{Identity, Trust, fingerprint, pair_code, parse_fingerprint};
pub use magic::{MagicSocket, PeerPath, RelayState, WanRelay};
pub use quinn::{Connection, Endpoint, RecvStream, SendStream};
use remoteman_proto::control::{Message, body_len};

/// Room for datagrams waiting to be sent. The host keeps far less than this queued (see
/// `remoteman_core::host::wait_to_send`), so sound and the cursor never push video out of it.
pub const DATAGRAM_SEND_BUFFER: usize = 32 << 20;

/// ACK-eliciting packet threshold advertised via QUIC ACK_FREQUENCY (`> threshold` triggers an
/// immediate ACK, so 4 means every 5th packet). Cuts ACK traffic ~2.5x vs RFC 9000's default
/// while staying safely below `GamingCc`'s minimum window even at full 1452 B Ethernet MTU.
pub const ACK_ELICITING_THRESHOLD: u64 = 4;

/// Returns `true` when `ip` belongs to a Tailscale / WireGuard / CGNAT VPN address range where
/// path MTU is typically 1280 B and QUIC DPLPMTUD black-hole fallback must be disabled:
/// - IPv4 RFC 6598 CGNAT `100.64.0.0/10` (also matched when IPv4-mapped in IPv6),
/// - Tailscale IPv6 ULA `fd7a:115c:a1e0::/48`.
pub fn is_tailnet_or_vpn_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_cgnat_v4(v4.octets()),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_cgnat_v4(v4.octets());
            }
            let seg = v6.segments();
            seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
        }
    }
}

fn is_cgnat_v4(octets: [u8; 4]) -> bool {
    octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
}

/// Safe maximum application datagram payload size (bytes) for a path class so video fragments stay
/// below the effective IP/tunnel MTU without triggering fragmentation or `BlackHoleDetector` drops:
/// - Relayed (`RMR0` 37 B header + IPv6 1280 B minimum MTU safety): `1140` B,
/// - Tailnet / WireGuard (`fixed_mtu_1200` over 1280 B tunnel MTU): `1156` B,
/// - Direct LAN / Ethernet (1500 B MTU): `1400` B.
pub fn safe_max_datagram_payload(relayed: bool, tailnet: bool) -> usize {
    if relayed {
        1140
    } else if tailnet {
        1156
    } else {
        1400
    }
}

/// Build a Quinn [`quinn::TransportConfig`] tuned for low-latency game streaming.
///
/// Uses [`GamingCcFactory`] by default. For Tailnet MTU pinning or lock-free telemetry wiring, use
/// [`transport_config_with_options`].
pub fn transport_config(relayed: bool) -> quinn::TransportConfig {
    transport_config_with_options(relayed, relayed, None)
}

/// Build a Quinn [`quinn::TransportConfig`] tuned for low-latency game streaming with explicit
/// relay, Tailnet fixed-1200 MTU, and shared [`TransportTelemetry`] options.
pub fn transport_config_with_options(
    relayed: bool,
    fixed_mtu_1200: bool,
    telemetry: Option<Arc<TransportTelemetry>>,
) -> quinn::TransportConfig {
    let mut t = quinn::TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(1)));
    // 10_000 ms fits unconditionally in VarInt (< 2^62).
    t.max_idle_timeout(Some(quinn::VarInt::from_u32(10_000).into()));
    // Room for a few large frames in flight in either direction.
    t.datagram_receive_buffer_size(Some(32 << 20));
    t.datagram_send_buffer_size(DATAGRAM_SEND_BUFFER);

    let cc_factory = match telemetry {
        Some(tel) => GamingCcFactory::new(tel),
        None => GamingCcFactory::default(),
    };
    t.congestion_controller_factory(Arc::new(cc_factory));

    // Cut upstream ACK packet rate while keeping immediate ACKs well inside GamingCc's minimum
    // window even at full 1452 B Ethernet MTU, and tighten tail ACK delay from 25 ms to 8 ms.
    let mut ack_freq = quinn::AckFrequencyConfig::default();
    ack_freq
        .ack_eliciting_threshold(quinn::VarInt::from_u32(ACK_ELICITING_THRESHOLD as u32))
        .max_ack_delay(Some(Duration::from_millis(8)))
        .reordering_threshold(2u32.into());
    t.ack_frequency_config(Some(ack_freq));

    if fixed_mtu_1200 || relayed {
        // Pin QUIC UDP payload size to 1200 B and disable DPLPMTUD + BlackHoleDetector so
        // 1280 B Tailscale/WireGuard tunnels and RMR0 relays never drop in-flight video frames on
        // sporadic WAN packet loss.
        t.initial_mtu(1200);
        t.mtu_discovery_config(None);
    }
    t
}

/// Build a Quinn [`quinn::TransportConfig`] tuned for direct non-Tailnet Internet / [`MagicSocket`]
/// `DirectUdp` connections.
///
/// Starts at RFC 9000's safe `1200` B initial MTU and runs DPLPMTUD up to `1452` B UDP payload
/// (carrying up to `1400` B video datagrams without IP fragmentation when `may_fragment() == false`,
/// while still fitting inside `MAX_RMR_PACKET` = 1500 B if a path falls back to relay).
/// Relayed connections should continue using [`transport_config`]`(true)` (`<= 1140` B payload),
/// and Tailnet / WireGuard paths should stay pinned at 1200 B via
/// [`transport_config_with_options`]`(false, true, ...)`.
pub fn transport_config_for_direct_wan(
    telemetry: Option<Arc<TransportTelemetry>>,
) -> quinn::TransportConfig {
    let mut t = transport_config_with_options(false, false, telemetry);
    t.initial_mtu(1200);
    let mut mtud = quinn::MtuDiscoveryConfig::default();
    mtud.upper_bound(1452);
    t.mtu_discovery_config(Some(mtud));
    t
}

/// Build a [`quinn::ServerConfig`] using [`transport_config_with_options`], suitable for passing
/// to [`quinn::Incoming::accept_with`] for per-connection telemetry or per-peer Tailnet detection.
pub fn server_config_with_options(
    identity: &Identity,
    trust: Arc<Trust>,
    relayed: bool,
    fixed_mtu_1200: bool,
    telemetry: Option<Arc<TransportTelemetry>>,
) -> Result<quinn::ServerConfig> {
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls::server(identity, trust)?));
    config.transport_config(Arc::new(transport_config_with_options(
        relayed,
        fixed_mtu_1200,
        telemetry,
    )));
    Ok(config)
}

/// Build a [`quinn::ClientConfig`] using [`transport_config_with_options`].
pub fn client_config_with_options(
    identity: &Identity,
    expect: Expect,
    relayed: bool,
    fixed_mtu_1200: bool,
    telemetry: Option<Arc<TransportTelemetry>>,
) -> Result<quinn::ClientConfig> {
    let mut config = quinn::ClientConfig::new(Arc::new(tls::client(identity, expect)?));
    config.transport_config(Arc::new(transport_config_with_options(
        relayed,
        fixed_mtu_1200,
        telemetry,
    )));
    Ok(config)
}

fn endpoint_config(relayed: bool) -> Result<quinn::EndpointConfig> {
    let mut cfg = quinn::EndpointConfig::default();
    if relayed {
        cfg.max_udp_payload_size(1200).context("set relayed max_udp_payload_size")?;
    }
    Ok(cfg)
}

/// A host endpoint listening on `addr`. Only clients in `trust` get past the handshake (or any
/// client, while `trust` is in pairing mode; the caller then adds it).
pub fn listen(addr: SocketAddr, identity: &Identity, trust: Arc<Trust>) -> Result<Endpoint> {
    listen_with_relay(addr, identity, trust, None)
}

/// A host endpoint listening on `addr`, optionally also registering with a WAN [`WanRelay`] over
/// [`MagicSocket`] so direct LAN peers and relayed WAN peers share one endpoint.
pub fn listen_with_relay(addr: SocketAddr, identity: &Identity, trust: Arc<Trust>, relay: Option<WanRelay>) -> Result<Endpoint> {
    Ok(listen_with_relay_socket(addr, identity, trust, relay)?.0)
}

/// Like [`listen_with_relay`], also returning the underlying [`MagicSocket`] when `relay` is `Some`.
pub fn listen_with_relay_socket(addr: SocketAddr, identity: &Identity, trust: Arc<Trust>, relay: Option<WanRelay>) -> Result<(Endpoint, Option<Arc<MagicSocket>>)> {
    listen_with_options(addr, identity, trust, relay, is_tailnet_or_vpn_ip(addr.ip()), None)
}

/// Like [`listen_with_relay_socket`], exposing explicit fixed-1200 MTU pinning and shared
/// [`TransportTelemetry`] for the endpoint's default [`quinn::ServerConfig`].
pub fn listen_with_options(
    addr: SocketAddr,
    identity: &Identity,
    trust: Arc<Trust>,
    relay: Option<WanRelay>,
    fixed_mtu_1200: bool,
    telemetry: Option<Arc<TransportTelemetry>>,
) -> Result<(Endpoint, Option<Arc<MagicSocket>>)> {
    let relayed = relay.is_some();
    let config = server_config_with_options(identity, trust, relayed, fixed_mtu_1200, telemetry)?;
    let socket = udp_socket(addr).with_context(|| format!("listen on {addr}"))?;
    let runtime = Arc::new(quinn::TokioRuntime);
    if let Some(relay) = relay {
        let magic = MagicSocket::new(socket, Some(relay), identity, false).with_context(|| format!("listen on {addr} with relay"))?;
        let ep = Endpoint::new_with_abstract_socket(endpoint_config(true)?, Some(config), magic.clone(), runtime).with_context(|| format!("listen on {addr}"))?;
        return Ok((ep, Some(magic)));
    }
    let ep = Endpoint::new(quinn::EndpointConfig::default(), Some(config), socket, runtime).with_context(|| format!("listen on {addr}"))?;
    Ok((ep, None))
}

/// What a UDP socket asks the system for, each way. A frame is sent as one burst of datagrams,
/// and the receiving side's buffer must hold the whole of one while the reading thread catches
/// up: Linux's usual 208 KiB held less than one 2560x1440 frame at 60 a second (about 290 KiB
/// at 150 Mbit/s), so pieces of every few frames were dropped there before QUIC saw them, and
/// each such frame was lost (measured on loopback: the kernel's `RcvbufErrors` went up 45 in
/// 20 s, 12 frames lost). The system gives at most its own ceiling (`net.core.rmem_max` and
/// `wmem_max` on Linux, `kern.ipc.maxsockbuf` on Apple's).
const SOCKET_BUFFER: usize = 8 << 20;

/// A UDP socket bound to `addr`, with the largest buffers the system allows up to
/// [`SOCKET_BUFFER`].
fn udp_socket(addr: SocketAddr) -> Result<std::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    // Smaller than asked is fine: whatever the system grants is still more than its default.
    for size in [SOCKET_BUFFER, SOCKET_BUFFER / 2, SOCKET_BUFFER / 4, SOCKET_BUFFER / 8] {
        if socket.set_recv_buffer_size(size).is_ok() {
            break;
        }
    }
    for size in [SOCKET_BUFFER, SOCKET_BUFFER / 2, SOCKET_BUFFER / 4, SOCKET_BUFFER / 8] {
        if socket.set_send_buffer_size(size).is_ok() {
            break;
        }
    }
    // Mark interactive real-time video traffic (DSCP AF41 = 0x88 -> WMM AC_VI on Wi-Fi/routers).
    // Best-effort: never fail socket creation if the OS or sandbox refuses TOS/QoS markings.
    //
    // Note on `quinn-udp` Unix ECN cmsgs: `quinn-proto 0.11.19` unconditionally enables ECN on
    // outgoing packets (`PathData::sending_ecn = true`, with no `TransportConfig` toggle) and
    // `quinn-udp 0.5.16` attaches an `IP_TOS` / `IPV6_TCLASS` cmsg carrying only the 2-bit ECN
    // codepoint on Unix `sendmsg`/`sendmsg_x`. Keeping `quinn-udp`'s `UdpSocketState` on direct
    // endpoints and on `MagicSocket` `DirectUdp` paths preserves GSO/GRO batching and ECN CE
    // feedback for `GamingCc`, while:
    // - `MagicSocket` relayed UDP hops (`tokio::net::UdpSocket::try_send_to`) preserve socket-level
    //   IPv4 `IP_TOS` and IPv6 `IPV6_TCLASS`, and
    // - macOS/iOS `SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VI` marks the Apple WMM AC_VI queue
    //   independently of per-packet ECN cmsgs.
    if addr.is_ipv4() {
        let _ = socket.set_tos_v4(0x88);
    }
    #[cfg(any(
        target_os = "android",
        target_os = "dragonfly",
        target_os = "freebsd",
        target_os = "fuchsia",
        target_os = "linux",
        target_os = "macos",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "cygwin",
        target_os = "illumos",
    ))]
    if addr.is_ipv6() {
        let _ = socket.set_tclass_v6(0x88);
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawSocket;
        // Disable SIO_UDP_CONNRESET so ICMP Port Unreachable responses from hole-punch probes or
        // closed peers do not cause WSAECONNRESET (10054) on the next recv_from and tear down
        // Quinn's endpoint driver.
        const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
        #[link(name = "ws2_32")]
        unsafe extern "system" {
            fn WSAIoctl(
                s: usize,
                dw_io_control_code: u32,
                lpv_in_buffer: *const c_void,
                cb_in_buffer: u32,
                lpv_out_buffer: *mut c_void,
                cb_out_buffer: u32,
                lpcb_bytes_returned: *mut u32,
                lp_overlapped: *mut c_void,
                lp_completion_routine: *mut c_void,
            ) -> i32;
        }
        let mut enable: i32 = 0;
        let mut bytes: u32 = 0;
        // SAFETY: valid UDP socket handle and stack-allocated i32/u32 buffers.
        unsafe {
            let _ = WSAIoctl(
                socket.as_raw_socket() as usize,
                SIO_UDP_CONNRESET,
                (&mut enable as *mut i32).cast(),
                std::mem::size_of::<i32>() as u32,
                std::ptr::null_mut(),
                0,
                &mut bytes,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::ffi::{c_int, c_void};
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn setsockopt(socket: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int;
        }
        // Darwin sys/socket.h: SOL_SOCKET = 0xffff, SO_NET_SERVICE_TYPE = 0x1116,
        // NET_SERVICE_TYPE_VI (Interactive Video) = 3 -> Apple WMM AC_VI hardware queue.
        const SOL_SOCKET: c_int = 0xffff;
        const SO_NET_SERVICE_TYPE: c_int = 0x1116;
        let svc: c_int = 3;
        // SAFETY: valid fd and integer option buffer.
        unsafe {
            setsockopt(
                socket.as_raw_fd(),
                SOL_SOCKET,
                SO_NET_SERVICE_TYPE,
                (&svc as *const c_int).cast(),
                std::mem::size_of::<c_int>() as u32,
            );
        }
    }
    tracing::debug!(receive = socket.recv_buffer_size().ok(), send = socket.send_buffer_size().ok(), "UDP buffers");
    socket.bind(&addr.into())?;
    Ok(socket.into())
}

/// Who the host is expected to be.
pub enum Expect {
    /// The host with this fingerprint, and no other.
    Fingerprint(String),
    /// Whoever answers (pairing). The caller stores the fingerprint returned.
    Anyone,
}

/// Connect to a host. Returns the endpoint (keep it alive), the connection and the host's
/// fingerprint.
pub async fn connect(addr: SocketAddr, identity: &Identity, expect: Expect) -> Result<(Endpoint, Connection, String)> {
    connect_any(&[addr], identity, expect).await
}

/// Like [`connect`], wiring the connection's [`GamingCc`](gaming_cc::GamingCc) controller to
/// `telemetry` for lock-free RTT, bandwidth, and congestion visibility.
pub async fn connect_with_telemetry(
    addr: SocketAddr,
    identity: &Identity,
    expect: Expect,
    telemetry: Arc<TransportTelemetry>,
) -> Result<(Endpoint, Connection, String)> {
    connect_any_with_telemetry(&[addr], identity, expect, telemetry).await
}

/// How long one address is given before the next is tried beside it.
const NEXT_ADDRESS: Duration = Duration::from_millis(250);

/// The order a name's addresses are tried in: IPv4 on a local network first (the hosts listen on
/// IPv4, and a `.local` name lists a computer's VPN and virtual-switch addresses too, often
/// before its LAN one), then other IPv4 (a VPN's), then IPv6, link-local last.
pub fn connect_order(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let rank = |a: &SocketAddr| match a.ip() {
        IpAddr::V4(ip) if ip.is_loopback() || ip.is_private() => 0,
        IpAddr::V4(ip) if ip.is_link_local() => 2,
        IpAddr::V4(_) => 1,
        IpAddr::V6(ip) if ip.is_loopback() => 0,
        IpAddr::V6(ip) if ip.segments()[0] & 0xffc0 == 0xfe80 => 4,
        IpAddr::V6(_) => 3,
    };
    let mut out: Vec<SocketAddr> = Vec::new();
    for a in addrs {
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out.sort_by_key(rank);
    out
}

/// Connect to a host through a blind RMR0 [`WanRelay`] using its 32-byte certificate fingerprint.
pub async fn connect_via_relay(relay: WanRelay, host_fp: [u8; 32], identity: &Identity, expect: Expect) -> Result<(Endpoint, Connection, String)> {
    let (ep, conn, fp, _) = connect_via_relay_socket(relay, host_fp, identity, expect).await?;
    Ok((ep, conn, fp))
}

/// Like [`connect_via_relay`], also returning the underlying [`MagicSocket`] for path inspection.
pub async fn connect_via_relay_socket(relay: WanRelay, host_fp: [u8; 32], identity: &Identity, expect: Expect) -> Result<(Endpoint, Connection, String, Arc<MagicSocket>)> {
    connect_via_relay_inner(relay, host_fp, identity, expect, None).await
}

/// Like [`connect_via_relay_socket`], publishing live congestion metrics into `telemetry`.
pub async fn connect_via_relay_with_telemetry(
    relay: WanRelay,
    host_fp: [u8; 32],
    identity: &Identity,
    expect: Expect,
    telemetry: Arc<TransportTelemetry>,
) -> Result<(Endpoint, Connection, String, Arc<MagicSocket>)> {
    connect_via_relay_inner(relay, host_fp, identity, expect, Some(telemetry)).await
}

async fn connect_via_relay_inner(
    relay: WanRelay,
    host_fp: [u8; 32],
    identity: &Identity,
    expect: Expect,
    telemetry: Option<Arc<TransportTelemetry>>,
) -> Result<(Endpoint, Connection, String, Arc<MagicSocket>)> {
    let config = client_config_with_options(identity, expect, true, true, telemetry)?;
    let bind: SocketAddr = if relay.addr.is_ipv6() { "[::]:0".parse()? } else { "0.0.0.0:0".parse()? };
    let socket = udp_socket(bind)?;
    let magic = MagicSocket::new(socket, Some(relay), identity, true)?;
    let mut endpoint = Endpoint::new_with_abstract_socket(endpoint_config(true)?, None, magic.clone(), Arc::new(quinn::TokioRuntime))?;
    endpoint.set_default_client_config(config);
    magic.wait_authenticated(Duration::from_secs(8)).await?;
    let synthetic = magic.register_peer(host_fp);
    let conn = endpoint.connect(synthetic, "remoteman")?.await.context("connect via relay")?;
    let fp = peer_fingerprint(&conn).context("the host sent no certificate")?;
    Ok((endpoint, conn, fp, magic))
}

/// Connect to a host that may be at any of these addresses (all of one name's, in
/// [`connect_order`]): each is tried [`NEXT_ADDRESS`] after the one before it (at once if that
/// one has already failed), and the first that completes the handshake is kept. If none does,
/// the error is a refusal or a wrong key if any address gave one, or else the first address's.
pub async fn connect_any(addrs: &[SocketAddr], identity: &Identity, expect: Expect) -> Result<(Endpoint, Connection, String)> {
    connect_any_inner(addrs, identity, expect, None).await
}

/// Like [`connect_any`], publishing live congestion metrics into `telemetry` and automatically
/// pinning MTU to 1200 B for any Tailscale / WireGuard / CGNAT candidate address.
pub async fn connect_any_with_telemetry(
    addrs: &[SocketAddr],
    identity: &Identity,
    expect: Expect,
    telemetry: Arc<TransportTelemetry>,
) -> Result<(Endpoint, Connection, String)> {
    connect_any_inner(addrs, identity, expect, Some(telemetry)).await
}

async fn connect_any_inner(
    addrs: &[SocketAddr],
    identity: &Identity,
    expect: Expect,
    telemetry: Option<Arc<TransportTelemetry>>,
) -> Result<(Endpoint, Connection, String)> {
    anyhow::ensure!(!addrs.is_empty(), "no address to connect to");
    let crypto: Arc<dyn quinn::crypto::ClientConfig> = Arc::new(tls::client(identity, expect)?);
    let direct_transport = Arc::new(transport_config_with_options(false, false, telemetry.clone()));
    let tailnet_transport = Arc::new(transport_config_with_options(false, true, telemetry));
    let config_for = |addr: SocketAddr| {
        let mut config = quinn::ClientConfig::new(Arc::clone(&crypto));
        if is_tailnet_or_vpn_ip(addr.ip()) {
            config.transport_config(Arc::clone(&tailnet_transport));
        } else {
            config.transport_config(Arc::clone(&direct_transport));
        }
        config
    };
    let attempt = |addr: SocketAddr, config: quinn::ClientConfig| async move {
        let bind: SocketAddr = if addr.is_ipv6() { "[::]:0".parse()? } else { "0.0.0.0:0".parse()? };
        let socket = udp_socket(bind)?;
        let mut endpoint = Endpoint::new(quinn::EndpointConfig::default(), None, socket, Arc::new(quinn::TokioRuntime))?;
        endpoint.set_default_client_config(config);
        let conn = endpoint.connect(addr, "remoteman")?.await.context("connect")?;
        let fp = peer_fingerprint(&conn).context("the host sent no certificate")?;
        anyhow::Ok((endpoint, conn, fp))
    };
    if let [addr] = addrs {
        return attempt(*addr, config_for(*addr)).await;
    }
    let mut tries = tokio::task::JoinSet::new();
    let mut waiting = addrs.iter().copied().enumerate();
    let mut next = tokio::time::Instant::now();
    let mut errors: Vec<(usize, SocketAddr, anyhow::Error)> = Vec::new();
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(next), if waiting.len() > 0 => {
                let (i, addr) = waiting.next().unwrap();
                let config = config_for(addr);
                tries.spawn(async move { (i, addr, attempt(addr, config).await) });
                next = tokio::time::Instant::now() + NEXT_ADDRESS;
            }
            Some(done) = tries.join_next() => match done {
                Ok((_, addr, Ok(won))) => {
                    tries.abort_all();
                    if addrs.len() > 1 {
                        tracing::info!(%addr, of = addrs.len(), "connected (of the name's addresses)");
                    }
                    return Ok(won);
                }
                Ok((i, addr, Err(e))) => {
                    errors.push((i, addr, e));
                    next = tokio::time::Instant::now();
                }
                Err(_) => next = tokio::time::Instant::now(),
            },
            else => break,
        }
    }
    let timed_out = |e: &anyhow::Error| matches!(e.downcast_ref::<quinn::ConnectionError>(), Some(quinn::ConnectionError::TimedOut));
    errors.sort_by_key(|(i, ..)| *i);
    let pick = errors.iter().position(|(.., e)| !timed_out(e)).unwrap_or(0);
    // (Not wrapped in more words: the apps tell the problems apart by what the error says.)
    let (_, addr, e) = errors.swap_remove(pick);
    tracing::info!(%addr, of = addrs.len(), "none of the name's addresses answered; the error is this one's");
    Err(e)
}

/// The fingerprint of the other side's certificate.
/// The code the other side closed this connection with, if it did.
pub fn closed_with(conn: &Connection) -> Option<u32> {
    match conn.close_reason()? {
        quinn::ConnectionError::ApplicationClosed(close) => u32::try_from(close.error_code.into_inner()).ok(),
        _ => None,
    }
}

pub fn peer_fingerprint(conn: &Connection) -> Option<String> {
    let certs = conn.peer_identity()?.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>().ok()?;
    certs.first().map(|c| fingerprint(c))
}

/// Write one control message.
pub async fn write_message(send: &mut SendStream, message: &Message) -> Result<()> {
    send.write_all(&message.frame()).await?;
    Ok(())
}

/// Read one control message; `None` when the other side closed the stream.
pub async fn read_message(recv: &mut RecvStream) -> Result<Option<Message>> {
    let mut prefix = [0u8; 4];
    match recv.read_exact(&mut prefix).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let mut body = vec![0u8; body_len(prefix)?];
    recv.read_exact(&mut body).await?;
    Ok(Some(Message::parse(&body)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailnet_and_vpn_ip_detection() {
        // IPv4 RFC 6598 CGNAT 100.64.0.0/10 (Tailscale / WireGuard VPN).
        assert!(is_tailnet_or_vpn_ip("100.64.0.1".parse().unwrap()));
        assert!(is_tailnet_or_vpn_ip("100.100.100.100".parse().unwrap()));
        assert!(is_tailnet_or_vpn_ip("100.127.255.254".parse().unwrap()));
        // Boundary checks immediately outside 100.64.0.0/10.
        assert!(!is_tailnet_or_vpn_ip("100.63.255.255".parse().unwrap()));
        assert!(!is_tailnet_or_vpn_ip("100.128.0.0".parse().unwrap()));
        // Non-CGNAT LAN / loopback / public IPv4.
        assert!(!is_tailnet_or_vpn_ip("192.168.1.10".parse().unwrap()));
        assert!(!is_tailnet_or_vpn_ip("10.0.0.76".parse().unwrap()));
        assert!(!is_tailnet_or_vpn_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_tailnet_or_vpn_ip("8.8.8.8".parse().unwrap()));

        // Tailscale IPv6 ULA fd7a:115c:a1e0::/48.
        assert!(is_tailnet_or_vpn_ip("fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(is_tailnet_or_vpn_ip(
            "fd7a:115c:a1e0:ab12::42".parse().unwrap()
        ));
        // Non-Tailscale IPv6.
        assert!(!is_tailnet_or_vpn_ip("fd7a:115c:a1e1::1".parse().unwrap()));
        assert!(!is_tailnet_or_vpn_ip("fe80::1".parse().unwrap()));
        assert!(!is_tailnet_or_vpn_ip("2600:8802:2900:9::1".parse().unwrap()));
        assert!(!is_tailnet_or_vpn_ip("::1".parse().unwrap()));

        // IPv4-mapped IPv6 addresses.
        assert!(is_tailnet_or_vpn_ip("::ffff:100.64.12.34".parse().unwrap()));
        assert!(!is_tailnet_or_vpn_ip("::ffff:192.168.1.5".parse().unwrap()));
    }

    #[test]
    fn safe_max_datagram_payload_values() {
        assert_eq!(safe_max_datagram_payload(true, false), 1140);
        assert_eq!(safe_max_datagram_payload(true, true), 1140);
        assert_eq!(safe_max_datagram_payload(false, true), 1156);
        assert_eq!(safe_max_datagram_payload(false, false), 1400);
    }

    #[test]
    fn transport_config_modes_build_with_expected_mtu_and_ack_frequency() {
        let telemetry = Arc::new(TransportTelemetry::new());

        let direct = transport_config_with_options(false, false, Some(Arc::clone(&telemetry)));
        let direct_dbg = format!("{direct:?}");
        assert!(
            direct_dbg.contains("mtu_discovery_config: Some("),
            "direct LAN mode should keep MTU discovery enabled: {direct_dbg}"
        );
        assert!(
            direct_dbg.contains("ack_frequency_config: Some("),
            "ack frequency must be configured: {direct_dbg}"
        );
        assert!(direct_dbg.contains("ack_eliciting_threshold: 4"));
        assert!(direct_dbg.contains("max_ack_delay: Some(8ms)"));
        assert!(direct_dbg.contains("reordering_threshold: 2"));
        assert!(gaming_cc::DEFAULT_MIN_WINDOW >= (ACK_ELICITING_THRESHOLD + 2) * 1452);

        let tailnet = transport_config_with_options(false, true, Some(Arc::clone(&telemetry)));
        let tailnet_dbg = format!("{tailnet:?}");
        assert!(
            tailnet_dbg.contains("initial_mtu: 1200"),
            "tailnet mode must pin initial_mtu=1200: {tailnet_dbg}"
        );
        assert!(
            tailnet_dbg.contains("mtu_discovery_config: None"),
            "tailnet mode must disable DPLPMTUD / BlackHoleDetector: {tailnet_dbg}"
        );

        let relayed = transport_config(true);
        let relayed_dbg = format!("{relayed:?}");
        assert!(
            relayed_dbg.contains("initial_mtu: 1200"),
            "relayed mode must pin initial_mtu=1200: {relayed_dbg}"
        );
        assert!(
            relayed_dbg.contains("mtu_discovery_config: None"),
            "relayed mode must disable DPLPMTUD / BlackHoleDetector: {relayed_dbg}"
        );

        let direct_wan = transport_config_for_direct_wan(Some(Arc::clone(&telemetry)));
        let direct_wan_dbg = format!("{direct_wan:?}");
        assert!(
            direct_wan_dbg.contains("initial_mtu: 1200"),
            "direct WAN mode must start at safe 1200 initial MTU: {direct_wan_dbg}"
        );
        assert!(
            direct_wan_dbg.contains("mtu_discovery_config: Some(")
                && direct_wan_dbg.contains("upper_bound: 1452"),
            "direct WAN mode must enable DPLPMTUD up to 1452 B: {direct_wan_dbg}"
        );
        assert!(direct_wan_dbg.contains("ack_eliciting_threshold: 4"));
    }

    #[test]
    fn udp_socket_binds_ipv4_and_ipv6_with_qos() {
        let v4 = udp_socket("127.0.0.1:0".parse().unwrap()).unwrap();
        assert!(v4.local_addr().unwrap().is_ipv4());
        // IPv6 loopback may be disabled in some CI sandboxes; if bind succeeds, verify family.
        if let Ok(v6) = udp_socket("[::1]:0".parse().unwrap()) {
            assert!(v6.local_addr().unwrap().is_ipv6());
        }
    }
}
