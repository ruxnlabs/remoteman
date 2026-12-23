//! Integration tests for `remoteman-core` LAN-first + automatic WAN relay fallback,
//! relay-only connections, WAN pairing pin persistence, and host/client path reporting.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use remoteman_core::host::{Accept, ClientInfo, Host, HostHandler, HostOptions, Link};
use remoteman_core::{
    Chroma, Client, Codec, ConnectionPath, Display, Event, Frame, Given, Handler, InputMode, Mode,
    Options, StreamInfo, WanRelay,
};
use remoteman_transport::relay_wire::{
    DATA_HEADER_LEN, MSG_DATA, RMR_MAGIC, RmrPacket, encode_peer_addrs, parse_rmr,
};
use ring::digest::{SHA256, digest};
use tokio::net::UdpSocket;
use tokio::sync::watch;

struct StubHost;
impl HostHandler for StubHost {
    fn connected(&mut self, c: &ClientInfo, _link: Link) -> Result<Accept, String> {
        Ok(Accept {
            mode: Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 },
            width: c.display.width,
            height: c.display.height,
            refresh: c.display.refresh,
            colour: "bt709".into(),
            sdr_white: 0,
            peak: 0,
        })
    }
    fn keyframe(&mut self) {}
    fn input(&mut self, _: Event) {}
    fn left(&mut self) {}
}

struct StubClient;
impl Handler for StubClient {
    fn stream(&mut self, _: &StreamInfo) {}
    fn frame(&mut self, _: &Frame, _: Option<i64>) {}
    fn closed(&mut self, _: &str) {}
}

fn encode_challenge(nonce: &[u8; 32], observed: SocketAddr) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&RMR_MAGIC);
    out.push(0x02);
    out.extend_from_slice(nonce);
    match observed.ip() {
        std::net::IpAddr::V4(v4) => {
            out.push(4);
            out.extend_from_slice(&v4.octets());
        }
        std::net::IpAddr::V6(v6) => {
            out.push(6);
            out.extend_from_slice(&v6.octets());
        }
    }
    out.extend_from_slice(&observed.port().to_le_bytes());
    out
}

fn encode_auth_ok(ttl_secs: u32) -> [u8; 9] {
    let mut out = [0u8; 9];
    out[..4].copy_from_slice(&RMR_MAGIC);
    out[4] = 0x04;
    out[5..9].copy_from_slice(&ttl_secs.to_le_bytes());
    out
}

struct MiniRelay {
    addr: SocketAddr,
    stop: watch::Sender<bool>,
    rt: Option<tokio::runtime::Runtime>,
}

impl MiniRelay {
    fn start(enable_punch: bool) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (stop, mut stop_rx) = watch::channel(false);
        let addr = rt.block_on(async {
            let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let addr = sock.local_addr().unwrap();
            tokio::spawn(async move {
                let mut peers: HashMap<[u8; 32], SocketAddr> = HashMap::new();
                let mut addrs: HashMap<SocketAddr, [u8; 32]> = HashMap::new();
                let mut pending: HashMap<[u8; 32], ([u8; 32], SocketAddr)> = HashMap::new();
                let mut seq = 1u64;
                let mut buf = [0u8; 2048];
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        res = sock.recv_from(&mut buf) => {
                            let Ok((n, from)) = res else { continue };
                            let pkt = &buf[..n];
                            if pkt.len() >= DATA_HEADER_LEN && pkt[..4] == RMR_MAGIC && pkt[4] == MSG_DATA {
                                let Some(&src_fp) = addrs.get(&from) else { continue };
                                let mut dst_fp = [0u8; 32];
                                dst_fp.copy_from_slice(&pkt[5..DATA_HEADER_LEN]);
                                if let Some(&dst_addr) = peers.get(&dst_fp) {
                                    let mut fwd = pkt.to_vec();
                                    fwd[5..DATA_HEADER_LEN].copy_from_slice(&src_fp);
                                    let _ = sock.send_to(&fwd, dst_addr).await;
                                }
                                continue;
                            }
                            match parse_rmr(pkt) {
                                Ok(RmrPacket::Hello { cert_der, .. }) => {
                                    let fp: [u8; 32] = digest(&SHA256, cert_der).as_ref().try_into().unwrap();
                                    let mut nonce = [0u8; 32];
                                    nonce[..8].copy_from_slice(&seq.to_le_bytes());
                                    seq += 1;
                                    pending.insert(nonce, (fp, from));
                                    let _ = sock.send_to(&encode_challenge(&nonce, from), from).await;
                                }
                                Ok(RmrPacket::Auth { nonce, .. }) => {
                                    if let Some((fp, expected_from)) = pending.remove(&nonce)
                                        && expected_from == from
                                    {
                                        peers.insert(fp, from);
                                        addrs.insert(from, fp);
                                        let _ = sock.send_to(&encode_auth_ok(60), from).await;
                                    }
                                }
                                Ok(RmrPacket::PeerAddrs { peer_fp, .. }) if enable_punch => {
                                    let Some(&src_fp) = addrs.get(&from) else { continue };
                                    if let Some(&dst_addr) = peers.get(&peer_fp) {
                                        let _ = sock.send_to(&encode_peer_addrs(&peer_fp, &[dst_addr]), from).await;
                                        if src_fp != peer_fp {
                                            let _ = sock.send_to(&encode_peer_addrs(&src_fp, &[from]), dst_addr).await;
                                        }
                                    }
                                }
                                Ok(RmrPacket::Keepalive) => {}
                                _ => {}
                            }
                        }
                    }
                }
            });
            addr
        });
        Self { addr, stop, rt: Some(rt) }
    }
}

impl Drop for MiniRelay {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_millis(200));
        }
    }
}

fn test_opts(host: String, state: std::path::PathBuf, pair: bool, wan_relay: Option<WanRelay>, expect_fingerprint: Option<String>) -> Options {
    Options {
        input_mode: InputMode::Legacy,
        host,
        state,
        name: "test-viewer".into(),
        pair,
        display: Display { width: 1280, height: 720, scale: 1.0, refresh: 60, placement: Default::default(), hdr: false, headroom: 0.0 },
        decoders: vec![Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 }],
        test_drop_one_in: None,
        test_delay_lost_ms: None,
        cursor: false,
        unlock: None,
        attach_only: false,
        wan_relay,
        expect_fingerprint,
    }
}

fn wait_relay_connected(host: &Host) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if host.relay_status().state == "connected" {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("host relay did not connect: {:?}", host.relay_status());
}

#[test]
fn lan_first_wins_when_direct_is_reachable() {
    let relay = MiniRelay::start(false);
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(HostOptions {
        input_mode: InputMode::Legacy,
        listen: "127.0.0.1:0".parse().unwrap(),
        state: dir.path().join("host"),
        name: "desk".into(),
        os: "test".into(),
        features: vec!["video".into()],
        pair: true,
        test_drop_one_in: None,
        wan_relay: Some(WanRelay::udp(relay.addr, None)),
    }, StubHost).unwrap();
    wait_relay_connected(&host);

    let client = Client::connect(
        test_opts(host.address.to_string(), dir.path().join("client"), true, Some(WanRelay::udp(relay.addr, None)), Some(host.fingerprint.clone())),
        StubClient,
    ).unwrap();
    assert_eq!(client.connection_path(), ConnectionPath::Direct);
    assert_eq!(client.relay_status().state, "off");
    assert_eq!(host.client_connection_path(), ConnectionPath::Direct);
    client.close();
    host.stop();
}

#[test]
fn unreachable_direct_falls_back_to_relay_and_persists_pin() {
    let relay = MiniRelay::start(false);
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(HostOptions {
        input_mode: InputMode::Legacy,
        listen: "127.0.0.1:0".parse().unwrap(),
        state: dir.path().join("host"),
        name: "desk".into(),
        os: "test".into(),
        features: vec!["video".into()],
        pair: true,
        test_drop_one_in: None,
        wan_relay: Some(WanRelay::udp(relay.addr, None)),
    }, StubHost).unwrap();
    wait_relay_connected(&host);

    // Closed local port simulates unreachable LAN host from outside the network.
    let fake_addr = "127.0.0.1:1".to_owned();
    let client_state = dir.path().join("client");
    let client = Client::connect(
        test_opts(fake_addr.clone(), client_state.clone(), true, Some(WanRelay::udp(relay.addr, None)), Some(host.fingerprint.clone())),
        StubClient,
    ).unwrap();
    assert_eq!(client.connection_path(), ConnectionPath::RelayedUdp);
    assert_eq!(client.relay_status().state, "connected");
    assert_eq!(host.client_connection_path(), ConnectionPath::RelayedUdp);
    assert!(remoteman_core::knows_host(&client_state, &fake_addr));
    client.close();

    // Second connect without pair/expect_fingerprint reuses the persisted pin.
    let client2 = Client::connect(
        test_opts(fake_addr, client_state, false, Some(WanRelay::udp(relay.addr, None)), None),
        StubClient,
    ).unwrap();
    assert_eq!(client2.connection_path(), ConnectionPath::RelayedUdp);
    client2.close();
    host.stop();
}

#[test]
fn relay_only_connects_and_given_expect_does_not_persist_pin() {
    let relay = MiniRelay::start(true);
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(HostOptions {
        input_mode: InputMode::Legacy,
        listen: "127.0.0.1:0".parse().unwrap(),
        state: dir.path().join("host"),
        name: "desk".into(),
        os: "test".into(),
        features: vec!["video".into()],
        pair: true,
        test_drop_one_in: None,
        wan_relay: Some(WanRelay::udp(relay.addr, None)),
    }, StubHost).unwrap();
    wait_relay_connected(&host);

    let host_key = format!("relay:{}", host.fingerprint);
    let client_state = dir.path().join("client");
    let client = Client::connect_given(
        test_opts(host_key.clone(), client_state.clone(), true, Some(WanRelay::udp(relay.addr, None)), None),
        Given { identity: None, expect: Some(host.fingerprint.clone()) },
        StubClient,
    ).unwrap();
    assert!(!remoteman_core::knows_host(&client_state, &host_key));
    // With punch enabled on loopback, path is RelayedUdp initially and upgrades to Direct.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && client.connection_path() != ConnectionPath::Direct {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(client.connection_path(), ConnectionPath::Direct);
    client.close();
    host.stop();
}

struct RelayGuard(std::process::Child);
impl Drop for RelayGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_udp_addr() -> SocketAddr {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

fn free_tcp_addr() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

fn wait_relay_state(host: &Host, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if host.relay_status().state == want {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("host relay did not reach state '{want}': {:?}", host.relay_status());
}

fn extract_tls_fp(line: &str) -> Option<String> {
    let idx = line.find("tls_cert_fp=")?;
    let rest = &line[idx + "tls_cert_fp=".len()..];
    let token: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    (token.len() == 64).then(|| token.to_ascii_lowercase())
}

/// Env-gated end-to-end test against a real `remoteman-relay` binary.
/// Set `REMOTEMAN_RELAY_BIN=/path/to/remoteman-relay` to run.
#[test]
fn live_remoteman_relay_udp_and_tls_e2e() {
    let Ok(bin) = std::env::var("REMOTEMAN_RELAY_BIN") else {
        return;
    };
    let udp_addr = free_udp_addr();
    let tls_addr = free_tcp_addr();
    let secret = "test-secret-42";
    let mut child = std::process::Command::new(&bin)
        .args([
            "--listen", &udp_addr.to_string(),
            "--tls-listen", &tls_addr.to_string(),
            "--tls-self-signed",
            "--token-secret", secret,
        ])
        .env("NO_COLOR", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn remoteman-relay");
    let stderr = child.stderr.take().unwrap();
    let _guard = RelayGuard(child);

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(fp) = extract_tls_fp(&line) {
                let _ = tx.send(fp);
            }
        }
    });
    let tls_fp = rx.recv_timeout(Duration::from_secs(5)).expect("timed out waiting for tls_cert_fp from remoteman-relay");

    // 1. Token-gated RMR0 UDP relay: connects cleanly; wrong token is rejected.
    let dir = tempfile::tempdir().unwrap();
    let udp_cfg = remoteman_core::RelayConfig { addr: udp_addr.to_string(), token: Some(secret.into()), ..Default::default() }
        .resolve().unwrap().unwrap();
    let host_udp = Host::start(HostOptions {
        input_mode: InputMode::Legacy,
        listen: "127.0.0.1:0".parse().unwrap(),
        state: dir.path().join("host-udp"),
        name: "live-udp".into(),
        os: "test".into(),
        features: vec!["video".into()],
        pair: true,
        test_drop_one_in: None,
        wan_relay: Some(udp_cfg.clone()),
    }, StubHost).unwrap();
    wait_relay_state(&host_udp, "connected");

    // LAN-first direct wins even with live UDP relay configured.
    let direct_client = Client::connect(
        test_opts(host_udp.address.to_string(), dir.path().join("c-direct"), true, Some(udp_cfg.clone()), Some(host_udp.fingerprint.clone())),
        StubClient,
    ).unwrap();
    assert_eq!(direct_client.connection_path(), ConnectionPath::Direct);
    direct_client.close();

    // Relay-only over real RMR0 UDP connects cleanly (reuse paired identity).
    let udp_client = Client::connect(
        test_opts(format!("relay:{}", host_udp.fingerprint), dir.path().join("c-direct"), false, Some(udp_cfg), Some(host_udp.fingerprint.clone())),
        StubClient,
    ).unwrap();
    assert_eq!(udp_client.host_name, "live-udp");
    assert_eq!(udp_client.host_fingerprint, host_udp.fingerprint);
    udp_client.close();

    // Wrong token must fail to connect via relay even when pairing is open.
    host_udp.set_pairing(true);
    let bad_cfg = remoteman_core::RelayConfig { addr: udp_addr.to_string(), token: Some("wrong-secret".into()), ..Default::default() }
        .resolve().unwrap().unwrap();
    let bad_res = Client::connect(
        test_opts(format!("relay:{}", host_udp.fingerprint), dir.path().join("c-bad"), true, Some(bad_cfg), Some(host_udp.fingerprint.clone())),
        StubClient,
    );
    assert!(bad_res.is_err(), "wrong relay token must be rejected");
    host_udp.stop();

    // 2. Token-gated TLS-only rm-relay-v0 fallback.
    let tls_cfg = remoteman_core::RelayConfig {
        addr: format!("tls://{tls_addr}"),
        tls_cert_fp: Some(tls_fp),
        token: Some(secret.into()),
        ..Default::default()
    }.resolve().unwrap().unwrap();
    let host_tls = Host::start(HostOptions {
        input_mode: InputMode::Legacy,
        listen: "127.0.0.1:0".parse().unwrap(),
        state: dir.path().join("host-tls"),
        name: "live-tls".into(),
        os: "test".into(),
        features: vec!["video".into()],
        pair: true,
        test_drop_one_in: None,
        wan_relay: Some(tls_cfg.clone()),
    }, StubHost).unwrap();
    wait_relay_state(&host_tls, "connected_tls");

    let tls_client = Client::connect(
        test_opts(format!("relay:{}", host_tls.fingerprint), dir.path().join("c-tls"), true, Some(tls_cfg), Some(host_tls.fingerprint.clone())),
        StubClient,
    ).unwrap();
    assert_eq!(tls_client.host_name, "live-tls");
    assert_eq!(tls_client.connection_path(), ConnectionPath::RelayedTls);
    tls_client.close();
    host_tls.stop();
}
