use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use quinn::{AsyncUdpSocket, Endpoint, EndpointConfig, TokioRuntime};
use remoteman_proto::control::Message;
use remoteman_transport::relay_wire::{
    DATA_HEADER_LEN, MAX_RMR_PACKET, MSG_DATA, RMR_MAGIC, RmrPacket, encode_peer_addrs, parse_rmr,
};
use remoteman_transport::{
    Expect, Identity, MagicSocket, PeerPath, TransportTelemetry, Trust, WanRelay,
    client_config_with_options, connect, connect_via_relay, connect_via_relay_socket,
    connect_via_relay_with_telemetry, listen_with_options, listen_with_relay,
    listen_with_relay_socket, parse_fingerprint, read_message, safe_max_datagram_payload,
    server_config_with_options, transport_config_for_direct_wan, write_message,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsAcceptor;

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

async fn spawn_in_process_relay(
    swapped_target: Option<([u8; 32], [u8; 32])>,
) -> (SocketAddr, watch::Sender<bool>) {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = watch::channel(false);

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
                    let pkt = &mut buf[..n];
                    if pkt.len() >= DATA_HEADER_LEN && pkt[..4] == RMR_MAGIC && pkt[4] == MSG_DATA {
                        let Some(&src_fp) = addrs.get(&from) else { continue };
                        let mut dst_fp = [0u8; 32];
                        dst_fp.copy_from_slice(&pkt[5..DATA_HEADER_LEN]);
                        if let Some((expected, rogue)) = swapped_target {
                            if dst_fp == expected {
                                dst_fp = rogue;
                            } else if src_fp == rogue {
                                // Swap returned src_fp to impersonate expected? No, leave real src_fp or
                                // even if relay lies and claims packet came from expected, TLS 1.3 cert check must reject!
                            }
                        }
                        if let Some(&dst_addr) = peers.get(&dst_fp) {
                            let claimed_src = if let Some((expected, rogue)) = swapped_target
                                && src_fp == rogue
                            {
                                expected
                            } else {
                                src_fp
                            };
                            pkt[5..DATA_HEADER_LEN].copy_from_slice(&claimed_src);
                            let _ = sock.send_to(pkt, dst_addr).await;
                        }
                        continue;
                    }
                    match parse_rmr(pkt) {
                        Ok(RmrPacket::Hello { cert_der, .. }) => {
                            let fp: [u8; 32] = Sha256::digest(cert_der).into();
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
                        Ok(RmrPacket::PeerAddrs { peer_fp, .. }) => {
                            let Some(&src_fp) = addrs.get(&from) else { continue };
                            let target = peers.get(&peer_fp).copied();
                            let list: Vec<SocketAddr> = target.into_iter().collect();
                            let _ = sock.send_to(&encode_peer_addrs(&peer_fp, &list), from).await;
                            if let Some(dst_addr) = target
                                && src_fp != peer_fp
                            {
                                let _ = sock
                                    .send_to(&encode_peer_addrs(&src_fp, &[from]), dst_addr)
                                    .await;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    (addr, stop_tx)
}

#[tokio::test]
async fn quic_stream_datagrams_and_simultaneous_direct_through_in_process_relay() {
    let (relay_addr, stop) = spawn_in_process_relay(None).await;
    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let lan_client_id = Identity::generate().unwrap();

    let trust = Arc::new(Trust::in_memory());
    trust.add(&client_id.fingerprint, "wan-client").unwrap();
    trust.add(&lan_client_id.fingerprint, "lan-client").unwrap();

    let relay_cfg = WanRelay::udp(relay_addr, Some("test".into()));
    let host_ep = listen_with_relay(
        "127.0.0.1:0".parse().unwrap(),
        &host_id,
        trust,
        Some(relay_cfg.clone()),
    )
    .unwrap();
    let host_direct_addr = host_ep.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let mut handled = 0usize;
        let mut tasks = Vec::new();
        while let Some(incoming) = host_ep.accept().await {
            let conn = incoming.await.unwrap();
            tasks.push(tokio::spawn(async move {
                let (mut send, mut recv) = conn.accept_bi().await.unwrap();
                let msg = read_message(&mut recv).await.unwrap().unwrap();
                assert!(matches!(msg, Message::Keyframe));
                write_message(
                    &mut send,
                    &Message::Status {
                        bitrate: Some(42_000),
                        host_us: None,
                    },
                )
                .await
                .unwrap();
                let dgram = conn.read_datagram().await.unwrap();
                assert_eq!(&dgram[..], b"ping-datagram");
                conn.send_datagram(b"pong-datagram".to_vec().into())
                    .unwrap();
                let _ = conn.closed().await;
            }));
            handled += 1;
            if handled == 2 {
                break;
            }
        }
        for t in tasks {
            let _ = t.await;
        }
        host_ep
    });

    // Give host MagicSocket a moment to finish RMR0 auth before client connects.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let host_fp_bytes = parse_fingerprint(&host_id.fingerprint).unwrap();
    let (wan_ep, wan_conn, got_fp) = connect_via_relay(
        relay_cfg,
        host_fp_bytes,
        &client_id,
        Expect::Fingerprint(host_id.fingerprint.clone()),
    )
    .await
    .unwrap();
    assert_eq!(got_fp, host_id.fingerprint);

    let (mut send, mut recv) = wan_conn.open_bi().await.unwrap();
    write_message(&mut send, &Message::Keyframe).await.unwrap();
    let reply = read_message(&mut recv).await.unwrap().unwrap();
    assert!(matches!(
        reply,
        Message::Status {
            bitrate: Some(42_000),
            ..
        }
    ));
    wan_conn
        .send_datagram(b"ping-datagram".to_vec().into())
        .unwrap();
    let dgram = wan_conn.read_datagram().await.unwrap();
    assert_eq!(&dgram[..], b"pong-datagram");

    // Direct LAN client connects to the very same host endpoint simultaneously!
    let (lan_ep, lan_conn, lan_fp) = connect(
        host_direct_addr,
        &lan_client_id,
        Expect::Fingerprint(host_id.fingerprint.clone()),
    )
    .await
    .unwrap();
    assert_eq!(lan_fp, host_id.fingerprint);
    let (mut lsend, mut lrecv) = lan_conn.open_bi().await.unwrap();
    write_message(&mut lsend, &Message::Keyframe).await.unwrap();
    assert!(matches!(
        read_message(&mut lrecv).await.unwrap().unwrap(),
        Message::Status {
            bitrate: Some(42_000),
            ..
        }
    ));
    lan_conn
        .send_datagram(b"ping-datagram".to_vec().into())
        .unwrap();
    assert_eq!(
        &lan_conn.read_datagram().await.unwrap()[..],
        b"pong-datagram"
    );

    wan_conn.close(0u32.into(), b"done");
    lan_conn.close(0u32.into(), b"done");
    let host_ep = server_task.await.unwrap();
    wan_ep.wait_idle().await;
    lan_ep.wait_idle().await;
    host_ep.close(0u32.into(), b"done");
    let _ = stop.send(true);
}

#[tokio::test]
async fn mitm_swapped_cert_rejected_by_tls13_over_relay() {
    let expected_host_id = Identity::generate().unwrap();
    let rogue_host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();

    let expected_fp = parse_fingerprint(&expected_host_id.fingerprint).unwrap();
    let rogue_fp = parse_fingerprint(&rogue_host_id.fingerprint).unwrap();

    let (relay_addr, stop) = spawn_in_process_relay(Some((expected_fp, rogue_fp))).await;

    let trust = Arc::new(Trust::in_memory());
    trust.set_pairing(true);
    let relay_cfg = WanRelay::udp(relay_addr, None);
    let rogue_ep = listen_with_relay(
        "127.0.0.1:0".parse().unwrap(),
        &rogue_host_id,
        trust,
        Some(relay_cfg.clone()),
    )
    .unwrap();
    tokio::spawn(async move {
        while let Some(inc) = rogue_ep.accept().await {
            let _ = inc.await;
        }
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let err = connect_via_relay(
        relay_cfg,
        expected_fp,
        &client_id,
        Expect::Fingerprint(expected_host_id.fingerprint.clone()),
    )
    .await
    .expect_err("MITM with wrong cert must fail TLS 1.3 verification");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("isn't the host that was paired") || msg.contains("certificate"),
        "unexpected error: {msg}"
    );
    let _ = stop.send(true);
}

#[tokio::test]
async fn m2_hole_punch_upgrades_to_direct_and_survives_relay_shutdown() {
    let (relay_addr, stop) = spawn_in_process_relay(None).await;
    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let trust = Arc::new(Trust::in_memory());
    trust.add(&client_id.fingerprint, "wan-client").unwrap();

    let relay_cfg = WanRelay::udp(relay_addr, Some("test".into()));
    let (host_ep, host_magic) = listen_with_relay_socket(
        "127.0.0.1:0".parse().unwrap(),
        &host_id,
        trust,
        Some(relay_cfg.clone()),
    )
    .unwrap();
    let host_magic = host_magic.unwrap();

    let server_task = tokio::spawn(async move {
        let incoming = host_ep.accept().await.unwrap();
        let conn = incoming.await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        while let Ok(Some(Message::Ping { id, client_us })) = read_message(&mut recv).await {
            write_message(
                &mut send,
                &Message::Pong {
                    id,
                    client_us,
                    host_us: 1,
                },
            )
            .await
            .unwrap();
        }
        host_ep
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let host_fp_bytes = parse_fingerprint(&host_id.fingerprint).unwrap();
    let client_fp_bytes = parse_fingerprint(&client_id.fingerprint).unwrap();
    let (wan_ep, wan_conn, _, client_magic) = connect_via_relay_socket(
        relay_cfg,
        host_fp_bytes,
        &client_id,
        Expect::Fingerprint(host_id.fingerprint.clone()),
    )
    .await
    .unwrap();

    // Wait up to 2s for \0RMD hole-punch promotion on both client and host.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if matches!(
            client_magic.peer_path(&host_fp_bytes),
            PeerPath::DirectUdp(_)
        ) && matches!(
            host_magic.peer_path(&client_fp_bytes),
            PeerPath::DirectUdp(_)
        ) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected DirectUdp promotion: client={:?} host={:?}",
            client_magic.peer_path(&host_fp_bytes),
            host_magic.peer_path(&client_fp_bytes)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Shut down the relay completely — QUIC stream & datagrams must keep flowing directly!
    let _ = stop.send(true);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let (mut send, mut recv) = wan_conn.open_bi().await.unwrap();
    for id in 1..=5 {
        write_message(
            &mut send,
            &Message::Ping {
                id,
                client_us: u64::from(id) * 10,
            },
        )
        .await
        .unwrap();
        let pong = read_message(&mut recv).await.unwrap().unwrap();
        assert!(matches!(pong, Message::Pong { id: got, .. } if got == id));
    }

    wan_conn.close(0u32.into(), b"done");
    wan_ep.wait_idle().await;
    let host_ep = server_task.await.unwrap();
    host_ep.close(0u32.into(), b"done");
}

#[tokio::test]
async fn m3_udp_blocked_falls_back_to_tls_tcp_relay() {
    let made = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let tls_cert_der = made.cert.der().to_vec();
    let tls_fp = hex::encode(Sha256::digest(&tls_cert_der));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_srv = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(tls_cert_der)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(made.key_pair.serialize_der())),
        )
        .unwrap();
    tls_srv.alpn_protocols = vec![b"rm-relay-v0".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(tls_srv));
    let tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_addr = tcp_listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = watch::channel(false);

    // Minimal in-process TLS framed relay server
    tokio::spawn(async move {
        type OutTx = mpsc::Sender<Vec<u8>>;
        let routes: Arc<std::sync::Mutex<HashMap<[u8; 32], OutTx>>> = Arc::default();
        let mut seq = 1u64;
        loop {
            tokio::select! {
                _ = stop_rx.changed() => break,
                res = tcp_listener.accept() => {
                    let Ok((stream, remote)) = res else { continue };
                    let acceptor = acceptor.clone();
                    let routes = routes.clone();
                    seq += 1;
                    let my_seq = seq;
                    tokio::spawn(async move {
                        let Ok(tls) = acceptor.accept(stream).await else { return };
                        let (mut reader, mut writer) = tokio::io::split(tls);
                        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
                        tokio::spawn(async move {
                            while let Some(pkt) = rx.recv().await {
                                let len = (pkt.len() as u16).to_le_bytes();
                                if writer.write_all(&len).await.is_err() || writer.write_all(&pkt).await.is_err() || writer.flush().await.is_err() {
                                    break;
                                }
                            }
                        });
                        let mut our_fp: Option<[u8; 32]> = None;
                        let mut pending_nonce = [0u8; 32];
                        pending_nonce[..8].copy_from_slice(&my_seq.to_le_bytes());
                        loop {
                            let mut lb = [0u8; 2];
                            if reader.read_exact(&mut lb).await.is_err() { break; }
                            let len = u16::from_le_bytes(lb) as usize;
                            if len > MAX_RMR_PACKET { break; }
                            let mut buf = vec![0u8; len];
                            if reader.read_exact(&mut buf).await.is_err() { break; }
                            if buf.len() >= DATA_HEADER_LEN && buf[..4] == RMR_MAGIC && buf[4] == MSG_DATA {
                                let Some(src_fp) = our_fp else { continue };
                                let mut dst_fp = [0u8; 32];
                                dst_fp.copy_from_slice(&buf[5..DATA_HEADER_LEN]);
                                let dst_tx = routes.lock().unwrap().get(&dst_fp).cloned();
                                if let Some(dst_tx) = dst_tx {
                                    buf[5..DATA_HEADER_LEN].copy_from_slice(&src_fp);
                                    let _ = dst_tx.try_send(buf);
                                }
                                continue;
                            }
                            match parse_rmr(&buf) {
                                Ok(RmrPacket::Hello { cert_der, .. }) => {
                                    let fp: [u8; 32] = Sha256::digest(cert_der).into();
                                    our_fp = Some(fp);
                                    let _ = tx.send(encode_challenge(&pending_nonce, remote)).await;
                                }
                                Ok(RmrPacket::Auth { nonce, .. }) if nonce == pending_nonce => {
                                    if let Some(fp) = our_fp {
                                        routes.lock().unwrap().insert(fp, tx.clone());
                                        let _ = tx.send(encode_auth_ok(60).to_vec()).await;
                                    }
                                }
                                _ => {}
                            }
                        }
                    });
                }
            }
        }
    });

    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let trust = Arc::new(Trust::in_memory());
    trust.add(&client_id.fingerprint, "tls-client").unwrap();

    // Point UDP relay at unreachable port 127.0.0.1:1 so UDP times out and falls back to TLS!
    let relay_cfg = WanRelay {
        addr: "127.0.0.1:1".parse().unwrap(),
        token: None,
        tls_addr: Some(tls_addr),
        tls_server_name: Some("localhost".into()),
        tls_cert_fp: Some(tls_fp),
        tls_only: false,
    };

    let (host_ep, host_magic) = listen_with_relay_socket(
        "127.0.0.1:0".parse().unwrap(),
        &host_id,
        trust,
        Some(relay_cfg.clone()),
    )
    .unwrap();
    let host_magic = host_magic.unwrap();

    let server_task = tokio::spawn(async move {
        let conn = host_ep.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        assert!(matches!(
            read_message(&mut recv).await.unwrap().unwrap(),
            Message::Keyframe
        ));
        write_message(
            &mut send,
            &Message::Status {
                bitrate: Some(12_345),
                host_us: None,
            },
        )
        .await
        .unwrap();
        let _ = conn.closed().await;
        host_ep
    });

    let host_fp_bytes = parse_fingerprint(&host_id.fingerprint).unwrap();
    let (wan_ep, wan_conn, got_fp, client_magic) = connect_via_relay_socket(
        relay_cfg,
        host_fp_bytes,
        &client_id,
        Expect::Fingerprint(host_id.fingerprint.clone()),
    )
    .await
    .unwrap();
    assert_eq!(got_fp, host_id.fingerprint);
    assert!(client_magic.is_using_tls());
    assert!(host_magic.is_using_tls());
    assert_eq!(client_magic.peer_path(&host_fp_bytes), PeerPath::RelayedTls);

    let (mut send, mut recv) = wan_conn.open_bi().await.unwrap();
    write_message(&mut send, &Message::Keyframe).await.unwrap();
    assert!(matches!(
        read_message(&mut recv).await.unwrap().unwrap(),
        Message::Status {
            bitrate: Some(12_345),
            ..
        }
    ));

    wan_conn.close(0u32.into(), b"done");
    wan_ep.wait_idle().await;
    let host_ep = server_task.await.unwrap();
    host_ep.close(0u32.into(), b"done");
    let _ = stop_tx.send(true);
}

#[tokio::test]
async fn direct_wan_magic_socket_gso_burst_and_telemetry_after_hole_punch() {
    let (relay_addr, stop) = spawn_in_process_relay(None).await;
    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let trust = Arc::new(Trust::in_memory());
    trust.add(&client_id.fingerprint, "wan-client").unwrap();

    let host_tel = Arc::new(TransportTelemetry::new());
    let client_tel = Arc::new(TransportTelemetry::new());
    let relay_cfg = WanRelay::udp(relay_addr, Some("test".into()));

    let (host_ep, host_magic) = listen_with_options(
        "127.0.0.1:0".parse().unwrap(),
        &host_id,
        trust,
        Some(relay_cfg.clone()),
        false,
        Some(Arc::clone(&host_tel)),
    )
    .unwrap();
    let host_magic = host_magic.unwrap();

    let host_magic_for_server = Arc::clone(&host_magic);
    let server_task = tokio::spawn(async move {
        let conn = host_ep.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        // Wait for client signal that hole-punch upgraded and relay is shut down.
        let msg = read_message(&mut recv).await.unwrap().unwrap();
        assert!(matches!(msg, Message::Keyframe));

        // Burst 64 video-sized datagrams to trigger GSO batching over the DirectUdp MagicSocket.
        let dgram_size = safe_max_datagram_payload(true, false);
        for seq in 0u16..64 {
            let mut payload = vec![(seq & 0xff) as u8; dgram_size];
            payload[0..2].copy_from_slice(&seq.to_le_bytes());
            conn.send_datagram(payload.into()).unwrap();
        }
        write_message(
            &mut send,
            &Message::Status {
                bitrate: Some(64),
                host_us: None,
            },
        )
        .await
        .unwrap();

        // Wait until client finishes reading and sends final ping.
        let done = read_message(&mut recv).await.unwrap().unwrap();
        assert!(matches!(done, Message::Ping { id: 99, .. }));
        let stats = conn.stats();
        if host_magic_for_server.max_transmit_segments() > 1 {
            assert!(
                stats.udp_tx.datagrams > stats.udp_tx.ios,
                "expected GSO batching (datagrams > ios) on DirectUdp MagicSocket burst: {stats:?}"
            );
        }
        let _ = conn.closed().await;
        host_ep
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let host_fp_bytes = parse_fingerprint(&host_id.fingerprint).unwrap();
    let client_fp_bytes = parse_fingerprint(&client_id.fingerprint).unwrap();
    let (wan_ep, wan_conn, _, client_magic) = connect_via_relay_with_telemetry(
        relay_cfg,
        host_fp_bytes,
        &client_id,
        Expect::Fingerprint(host_id.fingerprint.clone()),
        Arc::clone(&client_tel),
    )
    .await
    .unwrap();

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        assert!(!host_magic.may_fragment());
        assert!(!client_magic.may_fragment());
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if matches!(
            client_magic.peer_path(&host_fp_bytes),
            PeerPath::DirectUdp(_)
        ) && matches!(
            host_magic.peer_path(&client_fp_bytes),
            PeerPath::DirectUdp(_)
        ) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Kill the relay completely so every datagram flows exclusively over DirectUdp.
    let _ = stop.send(true);
    tokio::time::sleep(Duration::from_millis(40)).await;

    let (mut send, mut recv) = wan_conn.open_bi().await.unwrap();
    write_message(&mut send, &Message::Keyframe).await.unwrap();

    let dgram_size = safe_max_datagram_payload(true, false);
    let mut seen = [false; 64];
    for _ in 0..64 {
        let dg = tokio::time::timeout(Duration::from_secs(2), wan_conn.read_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(dg.len(), dgram_size);
        let seq = u16::from_le_bytes([dg[0], dg[1]]) as usize;
        assert!(seq < 64 && !seen[seq]);
        seen[seq] = true;
    }
    assert!(seen.iter().all(|&ok| ok));

    let status = read_message(&mut recv).await.unwrap().unwrap();
    assert!(matches!(
        status,
        Message::Status {
            bitrate: Some(64),
            ..
        }
    ));

    write_message(
        &mut send,
        &Message::Ping {
            id: 99,
            client_us: 1,
        },
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    assert!(host_tel.snapshot().acked_bytes > 0);
    assert!(client_tel.snapshot().acked_bytes > 0);

    wan_conn.close(0u32.into(), b"done");
    wan_ep.wait_idle().await;
    let host_ep = server_task.await.unwrap();
    host_ep.close(0u32.into(), b"done");
}

#[tokio::test]
async fn direct_wan_magic_socket_dplpmtud_reaches_1452_mtu() {
    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let trust = Arc::new(Trust::in_memory());
    trust.add(&client_id.fingerprint, "direct-wan-client").unwrap();

    let host_tel = Arc::new(TransportTelemetry::new());
    let client_tel = Arc::new(TransportTelemetry::new());

    let mut srv_cfg = server_config_with_options(
        &host_id,
        trust,
        false,
        false,
        Some(Arc::clone(&host_tel)),
    )
    .unwrap();
    srv_cfg.transport_config(Arc::new(transport_config_for_direct_wan(Some(Arc::clone(
        &host_tel,
    )))));

    let mut cli_cfg = client_config_with_options(
        &client_id,
        Expect::Fingerprint(host_id.fingerprint.clone()),
        false,
        false,
        Some(Arc::clone(&client_tel)),
    )
    .unwrap();
    cli_cfg.transport_config(Arc::new(transport_config_for_direct_wan(Some(Arc::clone(
        &client_tel,
    )))));

    let host_sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let host_magic = MagicSocket::new(host_sock, None, &host_id, false).unwrap();
    let host_ep = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(srv_cfg),
        host_magic.clone(),
        Arc::new(TokioRuntime),
    )
    .unwrap();
    let host_addr = host_ep.local_addr().unwrap();

    let client_sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let client_magic = MagicSocket::new(client_sock, None, &client_id, false).unwrap();
    let mut client_ep = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        client_magic.clone(),
        Arc::new(TokioRuntime),
    )
    .unwrap();
    client_ep.set_default_client_config(cli_cfg);

    let server_task = tokio::spawn(async move {
        let conn = host_ep.accept().await.unwrap().await.unwrap();
        let dg = tokio::time::timeout(Duration::from_secs(2), conn.read_datagram())
            .await
            .unwrap()
            .unwrap();
        conn.send_datagram(dg).unwrap();
        let _ = conn.closed().await;
        host_ep
    });

    let conn = client_ep
        .connect(host_addr, "remoteman")
        .unwrap()
        .await
        .unwrap();

    // Give DPLPMTUD a brief window to probe up from 1200 B to 1452 B over loopback.
    let target_payload = safe_max_datagram_payload(false, false); // 1400 B
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if conn.stats().path.current_mtu >= 1450
            && conn.max_datagram_size().is_some_and(|m| m >= target_payload)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected DPLPMTUD over MagicSocket to reach ~1452 MTU: stats={:?} max_dgram={:?}",
            conn.stats().path,
            conn.max_datagram_size()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Echo a full 1400 B direct-WAN video datagram over MagicSocket!
    let big = vec![0x5Au8; target_payload];
    conn.send_datagram(big.clone().into()).unwrap();
    let echoed = tokio::time::timeout(Duration::from_secs(2), conn.read_datagram())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&echoed[..], &big[..]);
    assert!(
        client_tel.snapshot().current_mtu >= 1450,
        "GamingCc telemetry should observe discovered direct WAN MTU: {:?}",
        client_tel.snapshot()
    );

    conn.close(0u32.into(), b"done");
    client_ep.wait_idle().await;
    let host_ep = server_task.await.unwrap();
    host_ep.close(0u32.into(), b"done");
}
