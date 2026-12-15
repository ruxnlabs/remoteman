//! QUIC between a remoteman client and host (docs/PROTOCOL.md): one connection carrying the
//! control stream, the input stream and video datagrams, with each side recognised by the
//! fingerprint of its certificate.

mod identity;
mod magic;
mod peer_table;
mod punch;
mod relay_loop;
mod relay_tls;
pub mod relay_wire;
mod tls;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
pub use identity::{Identity, Trust, fingerprint, pair_code, parse_fingerprint};
pub use magic::{MagicSocket, PeerPath, WanRelay};
pub use quinn::{Connection, Endpoint, RecvStream, SendStream};
use remoteman_proto::control::{Message, body_len};

/// Room for datagrams waiting to be sent. The host keeps far less than this queued (see
/// `remoteman_core::host::wait_to_send`), so sound and the cursor never push video out of it.
pub const DATAGRAM_SEND_BUFFER: usize = 32 << 20;

fn transport(relayed: bool) -> Result<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(1)));
    t.max_idle_timeout(Some(Duration::from_secs(10).try_into()?));
    // Room for a few large frames in flight in either direction.
    t.datagram_receive_buffer_size(Some(32 << 20));
    t.datagram_send_buffer_size(DATAGRAM_SEND_BUFFER);
    t.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
    if relayed {
        // Keep QUIC UDP payloads <= 1200 B so adding the 37 B RMR0 DATA header stays under 1280 B.
        t.initial_mtu(1160);
        t.mtu_discovery_config(None);
    }
    Ok(t)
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
    let relayed = relay.is_some();
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls::server(identity, trust)?));
    config.transport_config(Arc::new(transport(relayed)?));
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
    if addr.is_ipv4() {
        let _ = socket.set_tos_v4(0x88);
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

/// How long one address is given before the next is tried beside it.
const NEXT_ADDRESS: Duration = Duration::from_millis(250);

/// The order a name's addresses are tried in: IPv4 on a local network first (the hosts listen on
/// IPv4, and a `.local` name lists a computer's VPN and virtual-switch addresses too, often
/// before its LAN one), then other IPv4 (a VPN's), then IPv6, link-local last.
pub fn connect_order(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    use std::net::IpAddr;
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
    let mut config = quinn::ClientConfig::new(Arc::new(tls::client(identity, expect)?));
    config.transport_config(Arc::new(transport(true)?));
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
    anyhow::ensure!(!addrs.is_empty(), "no address to connect to");
    let mut config = quinn::ClientConfig::new(Arc::new(tls::client(identity, expect)?));
    config.transport_config(Arc::new(transport(false)?));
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
        return attempt(*addr, config).await;
    }
    let mut tries = tokio::task::JoinSet::new();
    let mut waiting = addrs.iter().copied().enumerate();
    let mut next = tokio::time::Instant::now();
    let mut errors: Vec<(usize, SocketAddr, anyhow::Error)> = Vec::new();
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(next), if waiting.len() > 0 => {
                let (i, addr) = waiting.next().unwrap();
                let config = config.clone();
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
