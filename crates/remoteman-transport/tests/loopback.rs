//! A host and a client on the loopback: trust, a control message each way, and datagrams.

use std::sync::Arc;

use remoteman_proto::control::Message;
use remoteman_transport::{Expect, Identity, Trust, connect, listen, peer_fingerprint, read_message, write_message};

#[tokio::test(flavor = "multi_thread")]
async fn paired_devices_talk_and_strangers_are_refused() {
    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let trust = Arc::new(Trust::in_memory());
    trust.add(&client_id.fingerprint, "test client").unwrap();
    let endpoint = listen("127.0.0.1:0".parse().unwrap(), &host_id, trust.clone()).unwrap();
    let addr = endpoint.local_addr().unwrap();

    let host_fp = host_id.fingerprint.clone();
    let client_fp = client_id.fingerprint.clone();
    let server = tokio::spawn(async move {
        let conn = endpoint.accept().await.unwrap().await.unwrap();
        assert_eq!(peer_fingerprint(&conn).unwrap(), client_fp);
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        assert_eq!(read_message(&mut recv).await.unwrap(), Some(Message::Keyframe));
        write_message(&mut send, &Message::Pong { id: 1, client_us: 2, host_us: 3 }).await.unwrap();
        conn.send_datagram(vec![7u8; 1000].into()).unwrap();
        // Hold the connection until the client has read everything, then let the stranger try.
        conn.closed().await;
        endpoint
    });

    let (_ep, conn, fp) = connect(addr, &client_id, Expect::Fingerprint(host_fp.clone())).await.unwrap();
    assert_eq!(fp, host_fp);
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_message(&mut send, &Message::Keyframe).await.unwrap();
    assert_eq!(read_message(&mut recv).await.unwrap(), Some(Message::Pong { id: 1, client_us: 2, host_us: 3 }));
    assert_eq!(conn.read_datagram().await.unwrap().len(), 1000);
    assert!(conn.max_datagram_size().unwrap() >= 1100);
    conn.close(0u32.into(), b"done");
    let endpoint = server.await.unwrap();

    // A client expecting another host refuses this one.
    let wrong = connect(addr, &client_id, Expect::Fingerprint("0".repeat(64))).await;
    assert!(wrong.is_err());

    // A client the host doesn't know is refused: the connection dies before any stream opens.
    let stranger = Identity::generate().unwrap();
    let accept = tokio::spawn(async move {
        let incoming = endpoint.accept().await.unwrap();
        incoming.await.is_err()
    });
    let refused = match connect(addr, &stranger, Expect::Anyone).await {
        Err(_) => true,
        Ok((_ep, conn, _)) => conn.open_bi().await.is_err() || {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            conn.close_reason().is_some()
        },
    };
    assert!(refused, "a stranger got in");
    assert!(accept.await.unwrap(), "the host accepted a stranger");
}

#[test]
fn identity_and_trust_persist() {
    let dir = tempfile::tempdir().unwrap();
    let a = Identity::load_or_create(dir.path()).unwrap();
    let b = Identity::load_or_create(dir.path()).unwrap();
    assert_eq!(a.fingerprint, b.fingerprint);
    assert_eq!(a.fingerprint.len(), 64);
    let path = dir.path().join("trusted");
    Trust::load(&path).add(&a.fingerprint, "Anna's iPad").unwrap();
    assert!(Trust::load(&path).contains(&a.fingerprint));
    assert!(!Trust::load(&path).contains(&"0".repeat(64)));
}

/// A name's addresses as `blackbox.local` gives them on the owner's PC: IPv6 link-local and
/// global, a Tailscale and virtual-switch IPv4, then the LAN one. The LAN's IPv4 comes first.
#[test]
fn a_names_addresses_are_tried_lan_ipv4_first() {
    let given: Vec<std::net::SocketAddr> = ["[fe80::aa7c:663b:b4b1:134a%24]:7791", "[2600:8802:2900:9::1]:7791", "100.122.187.23:7791", "10.0.0.76:7791", "172.18.0.1:7791", "[fd7a:115c:a1e0::1]:7791", "10.0.0.76:7791"]
        .iter()
        .map(|a| a.parse().unwrap_or_else(|_| a.replace("%24", "").parse().unwrap()))
        .collect();
    let order: Vec<String> = remoteman_transport::connect_order(given).iter().map(|a| a.to_string()).collect();
    assert_eq!(order[0], "10.0.0.76:7791");
    assert_eq!(order[1], "172.18.0.1:7791");
    assert_eq!(order[2], "100.122.187.23:7791");
    assert!(order[5].starts_with("[fe80::"), "{order:?}");
    assert_eq!(order.len(), 6, "the same address twice is tried once");
}

/// Addresses that never answer before the one the host is at: connected through it, without
/// waiting for the others to time out.
#[tokio::test(flavor = "multi_thread")]
async fn the_address_that_answers_is_the_one_kept() {
    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let trust = Arc::new(Trust::in_memory());
    trust.add(&client_id.fingerprint, "test client").unwrap();
    let endpoint = listen("127.0.0.1:0".parse().unwrap(), &host_id, trust).unwrap();
    let live = endpoint.local_addr().unwrap();
    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            if let Ok(conn) = incoming.await {
                tokio::spawn(async move { conn.closed().await });
            }
        }
    });
    // Ports where nothing listens: datagrams to them vanish (or come back refused).
    let dead: Vec<std::net::SocketAddr> = (0..3).map(|_| std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap()).collect();
    let mut addrs = dead.clone();
    addrs.push(live);
    let began = std::time::Instant::now();
    let (_ep, conn, fp) = remoteman_transport::connect_any(&addrs, &client_id, Expect::Fingerprint(host_id.fingerprint.clone())).await.unwrap();
    assert_eq!(fp, host_id.fingerprint);
    assert_eq!(conn.remote_address(), live);
    assert!(began.elapsed() < std::time::Duration::from_secs(3), "took {:?}", began.elapsed());

    // None answering: an error, not a hang.
    let none = remoteman_transport::connect_any(&dead, &client_id, Expect::Anyone).await;
    assert!(none.is_err());
}

/// Real QUIC loopback session exercising `GamingCc` end-to-end via `listen_with_options` and
/// `connect_with_telemetry`, verifying live lock-free telemetry updates and fixed-1200 MTU safety.
#[tokio::test(flavor = "multi_thread")]
async fn gaming_cc_telemetry_and_fixed_mtu_work_over_live_quic() {
    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let trust = Arc::new(Trust::in_memory());
    trust.add(&client_id.fingerprint, "test client").unwrap();

    let host_telemetry = Arc::new(remoteman_transport::TransportTelemetry::new());
    let (endpoint, _) = remoteman_transport::listen_with_options(
        "127.0.0.1:0".parse().unwrap(),
        &host_id,
        trust,
        None,
        true,
        Some(Arc::clone(&host_telemetry)),
    )
    .unwrap();
    let addr = endpoint.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let conn = endpoint.accept().await.unwrap().await.unwrap();
        let max_dgram = conn.max_datagram_size().unwrap();
        assert!(
            max_dgram >= remoteman_transport::safe_max_datagram_payload(false, true),
            "fixed 1200 MTU should carry safe tailnet payload (1156 B), max_datagram_size={max_dgram}"
        );
        // Send a small burst of video-sized datagrams to drive ACKs through GamingCc.
        let payload = vec![0x5Au8; remoteman_transport::safe_max_datagram_payload(false, true)];
        for _ in 0..32 {
            conn.send_datagram(payload.clone().into()).unwrap();
        }
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        assert_eq!(read_message(&mut recv).await.unwrap(), Some(Message::Keyframe));
        write_message(&mut send, &Message::Pong { id: 42, client_us: 1, host_us: 2 })
            .await
            .unwrap();
        conn.closed().await;
    });

    let client_telemetry = Arc::new(remoteman_transport::TransportTelemetry::new());
    let (_ep, conn, fp) = remoteman_transport::connect_with_telemetry(
        addr,
        &client_id,
        Expect::Fingerprint(host_id.fingerprint.clone()),
        Arc::clone(&client_telemetry),
    )
    .await
    .unwrap();
    assert_eq!(fp, host_id.fingerprint);

    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_message(&mut send, &Message::Keyframe).await.unwrap();
    assert_eq!(
        read_message(&mut recv).await.unwrap(),
        Some(Message::Pong { id: 42, client_us: 1, host_us: 2 })
    );

    // Read several datagrams so both sides have processed ACKs.
    for _ in 0..16 {
        let dg = tokio::time::timeout(std::time::Duration::from_secs(2), conn.read_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            dg.len(),
            remoteman_transport::safe_max_datagram_payload(false, true)
        );
    }

    // Give the host's endpoint loop a brief beat to process incoming ACKs.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let host_snap = host_telemetry.snapshot();
    assert!(
        host_snap.acked_bytes > 0,
        "host GamingCc should record acked bytes: {host_snap:?}"
    );
    assert!(
        host_snap.cwnd_bytes >= remoteman_transport::gaming_cc::DEFAULT_MIN_WINDOW,
        "host CWND should stay above minimum window: {host_snap:?}"
    );
    assert_eq!(
        host_snap.current_mtu, 1200,
        "fixed-MTU host should stay pinned at 1200 without DPLPMTUD probes: {host_snap:?}"
    );

    let client_snap = client_telemetry.snapshot();
    assert!(
        client_snap.acked_bytes > 0,
        "client GamingCc should record acked bytes: {client_snap:?}"
    );
    assert!(client_snap.cwnd_bytes >= remoteman_transport::gaming_cc::DEFAULT_MIN_WINDOW);

    conn.close(0u32.into(), b"done");
    server.await.unwrap();
}
