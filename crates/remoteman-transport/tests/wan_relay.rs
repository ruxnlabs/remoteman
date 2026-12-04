use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use remoteman_proto::control::Message;
use remoteman_transport::relay_wire::{DATA_HEADER_LEN, MSG_DATA, RMR_MAGIC, RmrPacket, parse_rmr};
use remoteman_transport::{
    Expect, Identity, Trust, WanRelay, connect, connect_via_relay, listen_with_relay,
    parse_fingerprint, read_message, write_message,
};
use sha2::{Digest, Sha256};
use tokio::net::UdpSocket;
use tokio::sync::watch;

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

    let relay_cfg = WanRelay {
        addr: relay_addr,
        token: Some("test".into()),
    };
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
            bitrate: Some(42_000)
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
            bitrate: Some(42_000)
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
    let relay_cfg = WanRelay {
        addr: relay_addr,
        token: None,
    };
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
