//! End-to-end synthetic WAN gaming simulation and integration test suite.
//!
//! Models a MacBook Air viewer connected over Tailnet Direct UDP (1280 B tunnel MTU, 32 ms RTT,
//! ±6 ms jitter, 1.5% bursty 3–4 packet drops, 35 Mbps bottleneck) to a host, verifying:
//! 1. Live QUIC session with `GamingCc`, `AckFrequencyConfig`, `TransportTelemetry`, WAN
//!    capability negotiation, `Configure { gaming }`, `VsyncDatagram`, `Client::wan_stats`,
//!    multi-fragment frames with interleaved FEC repair, audio, cursor, rumble, and `rtt_us`.
//! 2. 32 ms WAN 4-packet micro-burst drops and 2.5 ms out-of-order frame completions through
//!    `fragment_with_interleaved_parity` (stride 4, group 10, 1156 B payload) + `Reassembler`
//!    (`reorder_grace = 4 ms`) with zero frame loss and bit-exact reconstruction.
//! 3. Closed-loop `DatagramPacer` + `RateController` over a 32 ms RTT, 35 Mbps bottleneck from a
//!    150 Mbps ceiling: urgent audio/cursor preemption, 60% sub-frame video spread, WAN gentle
//!    start, smooth convergence without hitting the legacy 22.5 Mbps floor trap, and immunity to a
//!    single 20 ms Wi-Fi jitter spike.
//! 4. Live `Host` + `Client` (`InputMode::Clicks` + serial `InputBackend` worker): `Display(0)`
//!    deduplication preserving preview + click receipts, `pointer_by_fps` under preview mode,
//!    500-event held-worker `PointerBy` burst coalescing with zero disconnects, and race-free
//!    `Gamepad` press -> analog -> release final state.
//! 5. End-to-end RFC-2198 RED audio on Apple (`remoteman-audio` + `Packet::pack_red` wire format +
//!    `rm_audio_jitter_push`/`pull` FFI) under 10% packet loss and 3 ms out-of-order delivery with
//!    exact recovery counts, zero concealment, zero drops, and high-SNR stereo sine reconstruction.
//! 6. 32 ms WAN gaming recovery and tuning policy: Tailnet MTU pinning (`1200 B` / `1156 B`) with
//!    live `TransportTelemetry`, RTT-adaptive `recommend_fec` step-ups, `HostClock` `RttStats`
//!    under ±6 ms jitter + 40 ppm clock drift, and live `LostDatagram` -> `HostHandler::lost` ->
//!    `Link::send_recovery_frame` recovery without forcing an I-frame.

use std::net::IpAddr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use remoteman_core::clock::{HostClock, RTT_RING_CAPACITY};
use remoteman_core::host::{
    Accept, BUTTON_AT, ClickSample, ClientInfo, Host, HostHandler, HostOptions, InputBackend,
    InputConfig, Link, RELATIVE_START,
};
use remoteman_core::pacer::{
    CLEAN_WAN_QUINN_QUEUE_CAP, DEFAULT_WAN_QUINN_QUEUE_CAP, DatagramPacer, FecPolicy, Lane,
    MAX_BURST_PACKETS, MAX_CLEAN_BURST_PACKETS, PaceAction, recommend_fec,
};
use remoteman_core::rate::{
    NetworkSignal, QDELAY_CUT_US, RateController, RateState, WAN_FLOOR_CAP_BPS,
    WAN_GENTLE_START_BPS,
};
use remoteman_core::{
    Button, CLIENT_WAN_CAPABILITIES, Chroma, Client, Codec, Display, Event, Frame, Handler,
    InputMode, Message, Mode, Options, Packet, StreamInfo, WanStats,
};
use remoteman_proto::control::{
    CAP_FEC_INTERLEAVED, CAP_GAMING_HINT, CAP_LOST_DGRAM, CAP_SOUND_RED, CAP_VSYNC_PHASE,
    CAP_WAN_FEEDBACK,
};
use remoteman_proto::media::{self, GAMEPAD_FLAG_CONNECTED, KIND_SOUND, VsyncDatagram};
use remoteman_proto::video::{
    CursorAt, Frame as ProtoFrame, KIND_PARITY_INTERLEAVED, KIND_VIDEO, Reassembler,
    fragment_with_interleaved_parity,
};
use remoteman_transport::{
    Expect, Identity, TransportTelemetry, Trust, connect_with_telemetry, is_tailnet_or_vpn_ip,
    listen_with_options, safe_max_datagram_payload,
};

const WAIT: Duration = Duration::from_secs(5);
const MODE: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };

fn test_display() -> Display {
    Display {
        width: 1920,
        height: 1080,
        scale: 1.0,
        refresh: 60,
        placement: Default::default(),
        hdr: false,
        headroom: 0.0,
    }
}

fn test_accept() -> Accept {
    Accept {
        mode: MODE,
        width: 1920,
        height: 1080,
        refresh: 60,
        colour: "bt709".into(),
        sdr_white: 0,
        peak: 0,
    }
}

/// Deterministic LCG byte pattern so every fragment has unique, bit-verifiable contents.
fn deterministic_payload(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        out.push((state >> 56) as u8);
    }
    out
}

/// Test 1: Live loopback QUIC session verifying WAN capabilities, `Configure { gaming }`,
/// `VsyncDatagram`, `Client::wan_stats()`, multi-fragment 60 KB frames with interleaved FEC repair,
/// audio, cursor, rumble, and `HostHandler::rtt_us` delivery.
#[test]
fn wan_tailnet_live_quic_interleaved_fec_and_wan_stats() {
    enum HostEv {
        Connected(Link),
        Gaming(bool),
        Vsync(VsyncDatagram),
        Rtt(u64),
    }

    impl std::fmt::Debug for HostEv {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Connected(_) => f.write_str("Connected(<Link>)"),
                Self::Gaming(on) => f.debug_tuple("Gaming").field(on).finish(),
                Self::Vsync(p) => f.debug_tuple("Vsync").field(p).finish(),
                Self::Rtt(us) => f.debug_tuple("Rtt").field(us).finish(),
            }
        }
    }

    struct SimHost {
        tx: mpsc::Sender<HostEv>,
    }

    impl HostHandler for SimHost {
        fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
            let _ = self.tx.send(HostEv::Connected(link));
            Ok(test_accept())
        }
        fn keyframe(&mut self) {}
        fn input(&mut self, _: Event) {}
        fn left(&mut self) {}
        fn gaming(&mut self, on: bool) {
            let _ = self.tx.send(HostEv::Gaming(on));
        }
        fn vsync_phase(&mut self, phase: VsyncDatagram) {
            let _ = self.tx.send(HostEv::Vsync(phase));
        }
        fn rtt_us(&mut self, rtt_us: u64) {
            let _ = self.tx.send(HostEv::Rtt(rtt_us));
        }
    }

    #[derive(Debug)]
    enum ClientEv {
        Stream,
        Frame(Frame),
        Sound(Packet, u8),
        Cursor(f32, f32, bool),
        Rumble(u8, u8, u8),
        Closed(String),
    }

    struct SimClient {
        tx: mpsc::Sender<ClientEv>,
    }

    impl Handler for SimClient {
        fn stream(&mut self, _: &StreamInfo) {
            let _ = self.tx.send(ClientEv::Stream);
        }
        fn frame(&mut self, frame: &Frame, _: Option<i64>) {
            let _ = self.tx.send(ClientEv::Frame(frame.clone()));
        }
        fn sound_with_flags(&mut self, packet: &Packet, flags: u8) {
            let _ = self.tx.send(ClientEv::Sound(packet.clone(), flags));
        }
        fn cursor_at(&mut self, x: f32, y: f32, visible: bool) {
            let _ = self.tx.send(ClientEv::Cursor(x, y, visible));
        }
        fn rumble(&mut self, pad: u8, large: u8, small: u8) {
            let _ = self.tx.send(ClientEv::Rumble(pad, large, small));
        }
        fn closed(&mut self, reason: &str) {
            let _ = self.tx.send(ClientEv::Closed(reason.to_owned()));
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (host_tx, host_rx) = mpsc::channel();
    let (cli_tx, cli_rx) = mpsc::channel();

    let host = Host::start(
        HostOptions {
            input_mode: InputMode::Clicks,
            listen: "127.0.0.1:0".parse().unwrap(),
            state: dir.path().join("host"),
            name: "beast-host".into(),
            os: "linux".into(),
            features: vec![
                "video".into(),
                "input".into(),
                "cursor".into(),
                "sound".into(),
                "gamepad".into(),
                "configure".into(),
                BUTTON_AT.into(),
                RELATIVE_START.into(),
            ],
            pair: true,
            test_drop_one_in: None,
            wan_relay: None,
        },
        SimHost { tx: host_tx },
    )
    .unwrap();

    // Drop 1 in 17 received video/parity datagrams: strictly sparser than the 10-fragment parity
    // group (11 packets/block), so interleaved FEC repairs every single dropped data fragment with
    // zero lost frames.
    let client = Client::connect(
        Options {
            input_mode: InputMode::Clicks,
            host: host.address.to_string(),
            state: dir.path().join("client"),
            name: "macbook-air".into(),
            pair: true,
            display: test_display(),
            decoders: vec![MODE],
            test_drop_one_in: Some(17),
            test_delay_lost_ms: None,
            cursor: true,
            unlock: None,
            attach_only: false,
            wan_relay: None, expect_fingerprint: None,
        },
        SimClient { tx: cli_tx },
    )
    .unwrap();

    // Verify all Wave 1-3 WAN capability tokens are advertised by the host.
    for cap in [
        CAP_FEC_INTERLEAVED,
        CAP_LOST_DGRAM,
        CAP_VSYNC_PHASE,
        CAP_SOUND_RED,
        CAP_WAN_FEEDBACK,
        CAP_GAMING_HINT,
        remoteman_proto::control::CAP_FRAG_NACK,
    ] {
        assert!(
            client.host_has_feature(cap),
            "host missing WAN capability {cap}: {:?}",
            client.host_features
        );
    }
    assert_eq!(CLIENT_WAN_CAPABILITIES.len(), 7);
    assert!(client.host_has_vsync_phase());
    assert!(client.host_has_wan_feedback());
    assert!(client.host_has_input_datagrams());
    assert!(client.host_has_gamepad());

    // Capture the host Link from `connected`.
    let link = loop {
        match host_rx.recv_timeout(WAIT).expect("host connected") {
            HostEv::Connected(l) => break l,
            HostEv::Rtt(_) => {}
            other => panic!("unexpected host event before connect: {other:?}"),
        }
    };

    // Wait for `Handler::stream` on client before sending media datagrams.
    loop {
        match cli_rx.recv_timeout(WAIT).expect("client stream") {
            ClientEv::Stream => break,
            ClientEv::Cursor(..) => {}
            other => panic!("unexpected client event before stream: {other:?}"),
        }
    }

    // Verify `Message::Configure { gaming: Some(true) }` fires `HostHandler::gaming(true)`.
    // Because `Message::Features` precedes `Configure` on the ordered control stream, receiving
    // `Gaming(true)` also guarantees the host has enabled `CAP_FEC_INTERLEAVED`.
    client.send_message(Message::Configure {
        display: None,
        bitrate: None,
        decoders: None,
        adapt: None,
        gaming: Some(true),
    });

    // Verify `Client::send_vsync_phase` delivers exact `(next_vsync_host_us, period_us, margin_us)`.
    let expected_vsync = VsyncDatagram {
        next_vsync_host_us: 987_654_321,
        period_us: 8_333,
        margin_us: 1_500,
    };
    assert!(client.send_vsync_phase(
        expected_vsync.next_vsync_host_us,
        expected_vsync.period_us,
        expected_vsync.margin_us,
    ));

    let mut got_gaming = false;
    let mut got_vsync = None;
    let mut got_rtt = None;
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline && (!got_gaming || got_vsync.is_none()) {
        match host_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(HostEv::Gaming(true)) => got_gaming = true,
            Ok(HostEv::Vsync(p)) => got_vsync = Some(p),
            Ok(HostEv::Rtt(us)) if us > 0 => got_rtt = Some(us),
            Ok(HostEv::Gaming(false)) => panic!("unexpected gaming(false)"),
            Ok(HostEv::Connected(_)) => panic!("unexpected duplicate connect"),
            Ok(HostEv::Rtt(_)) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("host channel closed"),
        }
    }
    assert!(got_gaming, "HostHandler::gaming(true) never fired");
    assert_eq!(got_vsync, Some(expected_vsync));
    assert_eq!(link.vsync_phase(), Some(expected_vsync));

    // Register a rumble callback alongside Handler::rumble to verify both paths.
    let (cb_rumble_tx, cb_rumble_rx) = mpsc::channel();
    client.on_rumble(move |pad, large, small| {
        let _ = cb_rumble_tx.send((pad, large, small));
    });

    // Send 5 multi-fragment 60 KB frames (each ~45+ fragments + interleaved parity) plus urgent
    // audio, cursor, and rumble datagrams.
    let sent_frames: Vec<Vec<u8>> = (0..5u64)
        .map(|i| deterministic_payload(0x1000 + i, 60_000))
        .collect();
    let sound_payload_0 = vec![0xD1, 0xD2, 0xD3, 0xD4, 0xD5];
    let sound_payload_1 = vec![0xE1, 0xE2, 0xE3, 0xE4];
    let sender_link = link.clone();
    let frames_to_send = sent_frames.clone();
    let s0 = sound_payload_0.clone();
    let s1 = sound_payload_1.clone();
    let send_thread = std::thread::spawn(move || {
        for (idx, data) in frames_to_send.iter().enumerate() {
            let ts = sender_link.now_us();
            assert!(sender_link.send_frame(data, idx == 0, ts));
            if idx == 1 {
                sender_link.send_sound(true, 10, ts, &s0);
                sender_link.cursor_at_motion(0.375, 0.625, true, sender_link.cursor_motion());
            }
            if idx == 3 {
                sender_link.send_sound(false, 11, ts, &s1);
                sender_link.rumble(1, 210, 95);
            }
        }
    });

    let mut recv_frames = Vec::with_capacity(sent_frames.len());
    let mut recv_sounds = Vec::new();
    let mut got_cursor = false;
    let mut got_rumble = false;

    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline
        && (recv_frames.len() < sent_frames.len()
            || recv_sounds.len() < 2
            || !got_cursor
            || !got_rumble)
    {
        match cli_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ClientEv::Frame(f)) => recv_frames.push(f),
            Ok(ClientEv::Sound(p, flags)) => recv_sounds.push((p, flags)),
            Ok(ClientEv::Cursor(x, y, vis)) => {
                if vis && (x - 0.375).abs() < 1e-4 && (y - 0.625).abs() < 1e-4 {
                    got_cursor = true;
                }
            }
            Ok(ClientEv::Rumble(1, 210, 95)) => got_rumble = true,
            Ok(ClientEv::Closed(r)) => panic!("client closed unexpectedly: {r}"),
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    send_thread.join().unwrap();

    // Verify all 5 multi-fragment 60 KB frames arrived bit-exact with 0 losses and FEC repair active.
    assert_eq!(recv_frames.len(), sent_frames.len(), "missing frames");
    for (idx, (got, expected)) in recv_frames.iter().zip(&sent_frames).enumerate() {
        assert_eq!(got.number, idx as u32);
        assert_eq!(got.key, idx == 0);
        assert_eq!(&got.data, expected, "frame {idx} payload mismatch");
    }
    assert_eq!(client.stats().lost, 0, "FEC should have prevented all frame losses");

    // Verify audio, cursor, and rumble (both Handler and callback) arrived cleanly.
    assert_eq!(recv_sounds.len(), 2, "expected 2 sound packets, got {recv_sounds:?}");
    assert_eq!(recv_sounds[0].0.seq, 10);
    assert!(recv_sounds[0].0.start);
    assert_eq!(recv_sounds[0].0.data, sound_payload_0);
    assert_eq!(recv_sounds[0].1 & media::FLAG_START, media::FLAG_START);
    assert_eq!(recv_sounds[1].0.seq, 11);
    assert_eq!(recv_sounds[1].0.data, sound_payload_1);
    assert!(got_cursor, "expected cursor position (0.375, 0.625)");
    assert!(got_rumble, "expected Handler::rumble(1, 210, 95)");
    assert_eq!(cb_rumble_rx.recv_timeout(WAIT).unwrap(), (1, 210, 95));

    // Generate brief client->host traffic so client GamingCc telemetry and host telemetry_task
    // both have multi-sample RTT and bandwidth measurements.
    for _ in 0..4 {
        client.pointer_by_fps(1.0, 0.0);
        let _ = client.send_vsync_phase(987_654_321, 8_333, 1_500);
    }

    // Verify `HostHandler::rtt_us` delivery on the host.
    let deadline = Instant::now() + WAIT;
    while got_rtt.is_none() && Instant::now() < deadline {
        match host_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(HostEv::Rtt(us)) if us > 0 => got_rtt = Some(us),
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(got_rtt.is_some_and(|us| us > 0), "HostHandler::rtt_us never fired with > 0");

    // Verify `Client::wan_stats()` populates MTU, bandwidth estimate, RTT percentiles, and repairs.
    let mut wan = WanStats::default();
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        wan = client.wan_stats();
        if wan.max_datagram_size > 0
            && wan.estimated_bps > 0
            && wan.rtt_min_us > 0
            && wan.rtt_p50_us > 0
            && wan.rtt_p95_us > 0
            && wan.repaired > 0
        {
            break;
        }
        client.pointer_by_fps(0.5, 0.0);
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(wan.max_datagram_size >= 1156, "unexpected max_datagram_size: {wan:?}");
    assert!(wan.estimated_bps > 0, "expected positive GamingCc estimated_bps: {wan:?}");
    assert!(wan.rtt_min_us > 0, "expected rtt_min_us > 0: {wan:?}");
    assert!(wan.rtt_p50_us >= wan.rtt_min_us, "p50 < min: {wan:?}");
    assert!(wan.rtt_p95_us >= wan.rtt_p50_us, "p95 < p50: {wan:?}");
    assert!(wan.repaired > 0, "expected interleaved FEC repairs under 1-in-17 drops: {wan:?}");

    client.close();
    host.stop();
}

/// Test 2: Deterministic 32 ms Tailnet WAN simulation with 4-packet consecutive micro-burst drops
/// AND 2.5 ms out-of-order frame completions through `fragment_with_interleaved_parity` (stride 4,
/// group 10, max payload `safe_max_datagram_payload(false, true) == 1156 B`) into `Reassembler`
/// (`reorder_grace = 4 ms`).
#[test]
fn wan_32ms_burst_loss_interleaved_fec_and_reorder_rescue() {
    let tailnet_max = safe_max_datagram_payload(false, true);
    assert_eq!(tailnet_max, 1156);
    assert_eq!(
        recommend_fec(32_000, 0, 0, true),
        FecPolicy { stride: 4, group_size: 10 }
    );

    const FRAME_COUNT: usize = 24;
    const FRAME_INTERVAL_US: u64 = 16_666;
    const BASE_OWD_US: u64 = 16_000; // 32 ms RTT => 16 ms one-way base latency.

    let t0 = Instant::now();
    let mut expected_frames = Vec::with_capacity(FRAME_COUNT);
    let mut wire_events: Vec<(u64, u64, Vec<u8>)> = Vec::new();
    let mut seq_tiebreak = 0u64;

    // Frames whose final DATA fragments + covering parity are delayed so frame N+1 completes
    // 2.5 ms ahead of frame N, exercising the 4 ms reorder grace window. Frame 17 ALSO undergoes a
    // 4-packet consecutive drop, verifying interleaved FEC + reorder grace together on one frame.
    let ooo_delayed_frames: &[usize] = &[2, 6, 11, 17];
    let burst_drop_frames: &[(usize, usize)] = &[
        (0, 4),   // keyframe: drop data fragments 4..8
        (4, 15),  // P-frame: drop data fragments 15..19
        (9, 38),  // P-frame: straddles end of block 0 data (38, 39) and parity (40, 41)!
        (15, 7),  // P-frame: drop data fragments 7..11
        (17, 20), // P-frame: 4-packet burst drop + delayed completion (FEC + reorder rescue!)
        (20, 22), // P-frame: drop data fragments 22..26
    ];

    for n in 0..FRAME_COUNT {
        let len = if n == 0 {
            92_000 // ~82 data fragments + interleaved parity
        } else {
            54_000 + (n % 5) * 3_500 // ~48-60 data fragments + interleaved parity
        };
        let frame = ProtoFrame {
            key: n == 0,
            recovery: false,
            epoch: 1,
            number: n as u32,
            capture_us: n as u64 * FRAME_INTERVAL_US,
            data: deterministic_payload(0x2000 + n as u64, len),
        };
        let datagrams = fragment_with_interleaved_parity(tailnet_max, &frame, 4, 10);
        assert!(
            datagrams.iter().any(|p| p.first() == Some(&KIND_PARITY_INTERLEAVED)),
            "frame {n} must emit interleaved parity"
        );
        for pkt in &datagrams {
            assert!(
                pkt.len() <= tailnet_max,
                "datagram {} B exceeded Tailnet MTU cap {tailnet_max} B",
                pkt.len()
            );
        }

        let send_base_us = n as u64 * FRAME_INTERVAL_US;
        let drop_start = burst_drop_frames
            .iter()
            .find(|&&(f, _)| f == n)
            .map(|&(_, idx)| idx);
        let delay_tail = ooo_delayed_frames.contains(&n);
        let count = datagrams.len();
        // Identify the last data fragment index so delaying it (plus all trailing parity that
        // could repair it) truly defers frame N's completion until 2.5 ms after frame N+1.
        let last_data_idx = datagrams
            .iter()
            .rposition(|p| p.first() == Some(&KIND_VIDEO))
            .unwrap();

        for (idx, pkt) in datagrams.into_iter().enumerate() {
            // Drop 4 consecutive packets anywhere in the burst-loss frames.
            if let Some(start) = drop_start
                && idx >= start
                && idx < start + 4
            {
                continue;
            }

            // Pace fragments across 60% of the frame interval (~10 ms).
            let pace_offset_us = (idx as u64 * 10_000) / count.max(1) as u64;
            // Deterministic ±250 us micro-jitter creating genuine in-frame out-of-order arrivals.
            let micro_jitter_us = match (n + idx) % 5 {
                0 => 400,
                1 => 100,
                2 => 0,
                3 => 250,
                _ => 50,
            };

            // For OOO frames, hold back the final data fragment and its trailing parity block
            // until 2.5 ms AFTER frame `n + 1` completes (within the 4 ms reorder grace window).
            let mut arrival_us = send_base_us + pace_offset_us + BASE_OWD_US + micro_jitter_us;
            if delay_tail && idx >= last_data_idx {
                let next_frame_done_us = (n as u64 + 1) * FRAME_INTERVAL_US + 10_400 + BASE_OWD_US;
                arrival_us = next_frame_done_us + 2_500 + (idx - last_data_idx) as u64 * 50;
            }

            seq_tiebreak += 1;
            wire_events.push((arrival_us, seq_tiebreak, pkt));
        }

        expected_frames.push(frame);
    }

    // Deliver all surviving datagrams in exact simulated WAN arrival order.
    wire_events.sort_by_key(|&(arrival_us, seq, _)| (arrival_us, seq));

    let mut reassembler = Reassembler::new();
    reassembler.reset(1);
    reassembler.set_reorder_grace(Duration::from_millis(4));

    let mut delivered = Vec::with_capacity(FRAME_COUNT);
    for (arrival_us, _, pkt) in wire_events {
        let now = t0 + Duration::from_micros(arrival_us);
        while let Some(exp) = reassembler.next_expiry() {
            if exp <= now {
                let expired = reassembler.drain_expired_outcome(exp);
                assert_eq!(expired.missed, None, "unexpected frame eviction during grace window");
                delivered.extend(expired.frames);
            } else {
                break;
            }
        }
        let outcome = reassembler.push_at(&pkt, now).expect("valid datagram");
        assert_eq!(outcome.missed, None, "no frame should be lost under 4-packet bursts + 2.5 ms OOO");
        delivered.extend(outcome.frames);
    }
    assert_eq!(reassembler.take_lost(), None);
    assert_eq!(reassembler.next_expiry(), None, "no frames left stranded in reorder queue");

    let stats = reassembler.stats();
    assert_eq!(delivered.len(), expected_frames.len(), "expected all {FRAME_COUNT} frames");
    for (got, expected) in delivered.iter().zip(&expected_frames) {
        assert_eq!(got, expected, "frame {} was not bit-exact", expected.number);
    }
    // 4 frames lost 4 data fragments (16) + 1 frame straddled 2 data + 2 parity (2) => 18 repairs.
    assert!(stats.repaired >= 16, "expected >= 16 FEC repairs (req >= 4), got {stats:?}");
    assert!(
        stats.reorder_saved >= ooo_delayed_frames.len() as u64,
        "expected >= {} reorder rescues (req >= 1), got {stats:?}",
        ooo_delayed_frames.len()
    );
    assert_eq!(stats.reorder_evicted, 0, "expected 0 reorder evictions: {stats:?}");
    assert!(stats.ooo_packets > 0, "expected in-frame out-of-order packets observed: {stats:?}");
}

/// Test 3: `DatagramPacer` + `RateController` operating together across a simulated 32 ms RTT,
/// 35 Mbps WAN bottleneck starting from a 150 Mbps ceiling.
#[test]
fn wan_pacer_urgent_audio_preempts_video_and_rate_controller_converges() {
    let tailnet_max = safe_max_datagram_payload(false, true);
    assert_eq!(tailnet_max, 1156);

    // Part A: 120 KB (~105+ fragments) video frame + urgent audio/cursor preemption in DatagramPacer.
    // Clean WAN defaults to 42% spread (~7.0 ms at 60 Hz) and 14.4 KiB queue cap.
    let mut pacer = DatagramPacer::new(60);
    pacer.set_min_rtt_us(32_000);
    assert!(!pacer.is_lan_bypass());
    assert!(pacer.is_clean_wan());
    assert_eq!(pacer.max_quinn_queued_bytes(), CLEAN_WAN_QUINN_QUEUE_CAP);
    let expected_clean_spread = pacer.frame_spread();
    // 60 Hz => 16_666 us interval => 42% spread = 6_999 us (~7.0 ms).
    assert!((6_900..=7_050).contains(&expected_clean_spread.as_micros()));

    let big_frame = ProtoFrame {
        key: true,
        recovery: false,
        epoch: 1,
        number: 0,
        capture_us: 0,
        data: deterministic_payload(0x3000, 118_860),
    };
    let frags = fragment_with_interleaved_parity(tailnet_max, &big_frame, 4, 10);
    let data_frag_count = frags.iter().filter(|p| p.first() == Some(&KIND_VIDEO)).count();
    assert_eq!(data_frag_count, 105, "expected 105 data fragments for ~120 KB frame");
    let total_video_packets = frags.len();

    let t0 = Instant::now();
    pacer.enqueue_video_frame(frags.clone(), t0);

    // Send first video packet at t0, then inject urgent audio, cursor, and rumble packets while
    // video packets remain and even while simulating a saturated Quinn outgoing queue.
    let first = pacer.poll_next(t0, 0);
    assert!(matches!(first, PaceAction::Send(ref p) if p[0] == KIND_VIDEO));

    let audio_pkt = Packet {
        kind: KIND_SOUND,
        start: true,
        seq: 1,
        time_us: 10_000,
        data: vec![0xAA; 80],
    }
    .write();
    let cursor_pkt = CursorAt { epoch: 1, visible: true, x: 0.5, y: 0.5 }.write();
    let rumble_pkt = media::Rumble { pad: 0, large: 120, small: 60 }.write().to_vec();

    pacer.enqueue(Lane::Urgent, audio_pkt.clone(), t0);
    pacer.enqueue(Lane::Urgent, cursor_pkt.clone(), t0);
    pacer.enqueue(Lane::Urgent, rumble_pkt.clone(), t0);

    // Urgent lane must preempt immediately at t0 with zero pacing delay even when Quinn's video
    // queue cap is exceeded.
    let over_clean_cap = CLEAN_WAN_QUINN_QUEUE_CAP + 2_400;
    assert_eq!(pacer.poll_next(t0, over_clean_cap), PaceAction::Send(audio_pkt));
    assert_eq!(pacer.poll_next(t0, over_clean_cap), PaceAction::Send(cursor_pkt));
    assert_eq!(pacer.poll_next(t0, over_clean_cap), PaceAction::Send(rumble_pkt));
    assert_eq!(pacer.video_packets_queued(), total_video_packets - 1);

    // Drain remaining video fragments on clean WAN and inject a mid-frame urgent audio packet at ~2 ms.
    let mut now = t0;
    let mut video_times_us = vec![0u64];
    let mut max_burst = 1usize;
    let mut burst_now = 1usize;
    let mut last_video_ts = t0;
    let mut injected_mid_audio = false;
    let mut mid_audio_delay_us = None;
    let mid_audio_pkt = Packet {
        kind: KIND_SOUND,
        start: false,
        seq: 2,
        time_us: 20_000,
        data: vec![0xBB; 80],
    }
    .write();

    loop {
        if !injected_mid_audio && now.duration_since(t0) >= Duration::from_millis(2) {
            injected_mid_audio = true;
            let injected_at = now;
            pacer.enqueue(Lane::Urgent, mid_audio_pkt.clone(), injected_at);
            match pacer.poll_next(injected_at, 0) {
                PaceAction::Send(pkt) => {
                    assert_eq!(pkt, mid_audio_pkt, "mid-frame urgent audio must preempt video");
                    mid_audio_delay_us = Some(now.duration_since(injected_at).as_micros() as u64);
                }
                other => panic!("expected immediate urgent audio send, got {other:?}"),
            }
        }
        match pacer.poll_next(now, 0) {
            PaceAction::Send(pkt) => {
                assert!(matches!(pkt[0], KIND_VIDEO | KIND_PARITY_INTERLEAVED));
                if now == last_video_ts {
                    burst_now += 1;
                } else {
                    burst_now = 1;
                    last_video_ts = now;
                }
                max_burst = max_burst.max(burst_now);
                video_times_us.push(now.duration_since(t0).as_micros() as u64);
            }
            PaceAction::Wait(d) => {
                assert!(!d.is_zero());
                now += d;
            }
            PaceAction::Idle => break,
        }
    }

    assert_eq!(video_times_us.len(), total_video_packets);
    assert_eq!(mid_audio_delay_us, Some(0), "mid-frame urgent audio must have 0 us pacing delay");
    assert!(
        max_burst <= MAX_CLEAN_BURST_PACKETS,
        "clean WAN video micro-burst {max_burst} exceeded {MAX_CLEAN_BURST_PACKETS}"
    );
    let total_spread_us = *video_times_us.last().unwrap();
    assert!(
        total_spread_us.abs_diff(expected_clean_spread.as_micros() as u64) <= 100,
        "clean WAN video spread {total_spread_us} us differed from 42% frame spread {} us",
        expected_clean_spread.as_micros()
    );
    let mid_us = video_times_us[total_video_packets / 2];
    assert!(
        (3_000..=4_000).contains(&mid_us),
        "clean WAN midpoint video fragment left at {mid_us} us (expected ~3500 us)"
    );

    // Under WAN congestion (>= 8 ms queuing), pacer falls back smoothly to 60% spread (~10 ms),
    // shallow 9.6 KiB queue cap, and conservative 2..=4 micro-bursts.
    pacer.set_link_health(10_000, 0, 0);
    assert!(!pacer.is_clean_wan());
    assert_eq!(pacer.max_quinn_queued_bytes(), DEFAULT_WAN_QUINN_QUEUE_CAP);
    let expected_degraded_spread = pacer.frame_spread();
    assert!((9_900..=10_100).contains(&expected_degraded_spread.as_micros()));

    let t1 = now + Duration::from_millis(20);
    pacer.enqueue_video_frame(frags, t1);
    let mut now = t1;
    let mut degraded_times_us = Vec::with_capacity(total_video_packets);
    let mut degraded_max_burst = 0usize;
    let mut burst_now = 0usize;
    let mut last_ts = None;
    loop {
        match pacer.poll_next(now, 0) {
            PaceAction::Send(_) => {
                if last_ts == Some(now) {
                    burst_now += 1;
                } else {
                    burst_now = 1;
                    last_ts = Some(now);
                }
                degraded_max_burst = degraded_max_burst.max(burst_now);
                degraded_times_us.push(now.duration_since(t1).as_micros() as u64);
            }
            PaceAction::Wait(d) => now += d,
            PaceAction::Idle => break,
        }
    }
    assert!(
        degraded_max_burst <= MAX_BURST_PACKETS,
        "degraded WAN micro-burst {degraded_max_burst} exceeded {MAX_BURST_PACKETS}"
    );
    let degraded_total_us = *degraded_times_us.last().unwrap();
    assert!(
        degraded_total_us.abs_diff(expected_degraded_spread.as_micros() as u64) <= 100,
        "degraded WAN spread {degraded_total_us} us differed from 60% frame spread {} us",
        expected_degraded_spread.as_micros()
    );

    // Part B: Closed-loop DatagramPacer + RateController on a 32 ms RTT, 35 Mbps WAN bottleneck
    // starting from a 150 Mbps ceiling.
    let mut rc = RateController::new(150_000_000);
    // LAN floor would be 22.5 Mbps (15% of 150 Mbps).
    assert_eq!(rc.floor(), 22_500_000);
    // WAN gentle start on 32 ms RTT caps initial rate at 30 Mbps, enters FastProbe, and lowers
    // floor to 6 Mbps (escaping the legacy 22.5 Mbps floor trap).
    assert_eq!(rc.apply_wan_gentle_start(32_000), Some(WAN_GENTLE_START_BPS));
    assert_eq!(rc.state(), RateState::FastProbe);
    assert!(rc.is_wan_mode());
    assert_eq!(rc.floor(), WAN_FLOOR_CAP_BPS);

    let link_bps: f64 = 35_000_000.0;
    let router_buffer_bits: f64 = link_bps * 0.080; // 80 ms bottleneck buffer
    let mut queue_bits: f64 = 0.0;
    let mut router_drops = 0u32;
    let mut ecn_marks_seen = 0u64;
    let mut sim_now = Instant::now();
    let step = Duration::from_millis(100);
    let mut history_bps = Vec::with_capacity(120);

    let mut loop_pacer = DatagramPacer::new(60);
    loop_pacer.set_min_rtt_us(32_000);

    // Drive 12 seconds (120 x 100 ms ticks = 6 frames/tick at 60 Hz) through pacer + bottleneck.
    for tick in 0..120u32 {
        let target_bps = rc.target();
        loop_pacer.set_target_bps(target_bps);

        // Pace one representative frame of `target_bps / (8 * 60)` bytes to measure live pacer dwell.
        let frame_bytes = (target_bps as usize / (8 * 60)).max(tailnet_max);
        let pkt_count = frame_bytes.div_ceil(tailnet_max);
        let frame_pkts = (0..pkt_count).map(|_| vec![0x5Au8; tailnet_max]);
        let mut pacer_t = sim_now;
        loop_pacer.enqueue_video_frame(frame_pkts, pacer_t);
        loop {
            match loop_pacer.poll_next(pacer_t, 0) {
                PaceAction::Send(_) => {}
                PaceAction::Wait(d) => pacer_t += d,
                PaceAction::Idle => break,
            }
        }

        // Advance the 35 Mbps bottleneck queue by 100 ms.
        let sent_bits = target_bps as f64 * 0.100;
        let drained_bits = link_bps * 0.100;
        queue_bits = (queue_bits + sent_bits - drained_bits).max(0.0);
        if queue_bits > router_buffer_bits {
            router_drops += 1;
            queue_bits = router_buffer_bits;
        }
        let qdelay_us = (queue_bits / link_bps * 1_000_000.0) as u64;
        loop_pacer.set_link_health(qdelay_us, 0, 0);
        // Inject an ECN CE mark whenever bottleneck queuing crosses 14 ms (RFC 3168 / FQ-CoDel).
        let ecn_ce = u64::from(qdelay_us > 14_000);
        ecn_marks_seen += ecn_ce;

        let sig = NetworkSignal {
            min_rtt_us: 32_000,
            smoothed_rtt_us: 32_000 + qdelay_us,
            queuing_delay_us: qdelay_us,
            estimated_bps: link_bps as u64,
            ecn_ce_delta: ecn_ce,
            pacer_dwell_us: loop_pacer.avg_dwell_us(),
            fec_repaired_delta: 0,
            packets_sent_delta: (pkt_count * 6) as u32,
            actual_bps: target_bps as u64,
            app_limited: false,
        };
        rc.observe_network(sig, sim_now);
        history_bps.push(rc.target());
        sim_now += step;
        let _ = tick;
    }

    assert_eq!(router_drops, 0, "proactive control should avoid router tail drops");
    assert!(ecn_marks_seen > 0, "test must exercise queuing + ECN CE above 35 Mbps");

    // Verify smooth convergence near 30-35 Mbps over the settled second half without wild swings
    // or collapsing to the legacy 22.5 Mbps floor trap.
    let settled = &history_bps[60..];
    let min_settled = *settled.iter().min().unwrap();
    let max_settled = *settled.iter().max().unwrap();
    let avg_settled = settled.iter().map(|&b| b as u64).sum::<u64>() / settled.len() as u64;
    assert!(
        min_settled >= 27_000_000 && max_settled <= 39_000_000,
        "settled bitrate drifted outside tight 30-35 Mbps band: min={min_settled}, max={max_settled}"
    );
    assert!(
        (29_500_000..=36_000_000).contains(&avg_settled),
        "average settled bitrate {avg_settled} not near 30-35 Mbps"
    );

    // Part C: Single 20 ms Wi-Fi jitter spike must NOT trigger a false bitrate cut.
    // First settle cleanly at 1 ms queuing delay.
    for _ in 0..10 {
        let clean = NetworkSignal {
            min_rtt_us: 32_000,
            smoothed_rtt_us: 33_000,
            queuing_delay_us: 1_000,
            estimated_bps: 40_000_000,
            pacer_dwell_us: 9_000,
            packets_sent_delta: 200,
            ..Default::default()
        };
        rc.observe_network(clean, sim_now);
        sim_now += step;
    }
    let before_spike = rc.target();
    let spike = NetworkSignal {
        min_rtt_us: 32_000,
        smoothed_rtt_us: 34_000,
        queuing_delay_us: 20_000,
        estimated_bps: 40_000_000,
        pacer_dwell_us: 10_000,
        packets_sent_delta: 200,
        ..Default::default()
    };
    assert_eq!(
        rc.observe_network(spike, sim_now),
        None,
        "single 20 ms Wi-Fi jitter spike must not cut bitrate"
    );
    assert_eq!(rc.target(), before_spike);
    assert!(rc.ewma_queuing_delay_us() < QDELAY_CUT_US);

    // Part D: Verify WAN controller can smoothly drop BELOW legacy 22.5 Mbps floor on a 12 Mbps link.
    sim_now += Duration::from_millis(500);
    for _ in 0..25 {
        let tight = NetworkSignal {
            min_rtt_us: 32_000,
            smoothed_rtt_us: 56_000,
            queuing_delay_us: 24_000,
            estimated_bps: 12_000_000,
            ecn_ce_delta: 1,
            pacer_dwell_us: 18_000,
            packets_sent_delta: 120,
            actual_bps: rc.target() as u64,
            app_limited: false,
            ..Default::default()
        };
        rc.observe_network(tight, sim_now);
        sim_now += step;
    }
    assert!(
        rc.target() < 15_000_000 && rc.target() >= WAN_FLOOR_CAP_BPS,
        "WAN rate controller trapped above 15 Mbps on 12 Mbps link: {}",
        rc.target()
    );
}

/// Test 4: Real `Host` + `Client` (`InputMode::Clicks` + serial `InputBackend` worker) verifying:
/// - Repeated `Event::Display(0)` before `PointerTo`/`ButtonAt` is deduped and preserves preview.
/// - `Client::pointer_by_fps` delivers exact cumulative deltas even with `preview_enabled == true`.
/// - 500-event `PointerBy` burst while the input worker is held produces 0 disconnects
///   (`CAPACITY=1024` + `PointerBy` coalescing) and exact summed `(dx, dy)`.
/// - `Event::Gamepad` press -> analog move -> release delivers exact final state with zero stale
///   overwrite.
#[test]
fn wan_directwire_fps_display_dedup_pointer_coalesce_and_gamepad_race() {
    #[derive(Debug)]
    enum WorkerEv {
        Input(Event, Option<u64>),
        Held(mpsc::Sender<()>),
    }

    struct WorkerBackend {
        link: Link,
        tx: mpsc::Sender<WorkerEv>,
    }

    impl InputBackend for WorkerBackend {
        fn input(&mut self, event: Event) {
            if let Event::Text(ref s) = event
                && s == "hold_worker"
            {
                let (release_tx, release_rx) = mpsc::channel();
                let _ = self.tx.send(WorkerEv::Held(release_tx));
                release_rx.recv_timeout(WAIT).expect("worker release");
                return;
            }
            let _ = self.tx.send(WorkerEv::Input(event, None));
        }

        fn input_motion(&mut self, event: Event, id: u64) {
            assert_eq!(self.link.cursor_motion(), None, "motion published before injection");
            let _ = self.tx.send(WorkerEv::Input(event, Some(id)));
        }

        fn button_at_motion(
            &mut self,
            x: f32,
            y: f32,
            button: Button,
            down: bool,
            id: u64,
            receipt: Option<bool>,
        ) -> Option<ClickSample> {
            assert_eq!(self.link.cursor_motion(), None);
            let _ = self
                .tx
                .send(WorkerEv::Input(Event::ButtonAt { x, y, button, down }, Some(id)));
            receipt.map(|_| ClickSample { before: None, after: [x, y] })
        }

        fn pointer_moved(&mut self) {
            self.link
                .cursor_at_motion(0.25, 0.5, true, self.link.cursor_motion());
        }
    }

    struct InputHost {
        config_tx: mpsc::Sender<InputConfig>,
        worker_tx: mpsc::Sender<WorkerEv>,
        link: Option<Link>,
    }

    impl HostHandler for InputHost {
        fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
            let _ = self.config_tx.send(link.input_config());
            self.link = Some(link);
            Ok(test_accept())
        }
        fn input_backend(&mut self) -> Option<Box<dyn InputBackend>> {
            Some(Box::new(WorkerBackend {
                link: self.link.clone().unwrap(),
                tx: self.worker_tx.clone(),
            }))
        }
        fn keyframe(&mut self) {}
        fn input(&mut self, _: Event) {
            panic!("input should route through the serial InputBackend worker");
        }
        fn left(&mut self) {
            self.link = None;
        }
    }

    struct InputClient {
        stream_tx: mpsc::Sender<()>,
        click_tx: mpsc::Sender<Message>,
        closed_tx: mpsc::Sender<String>,
        closed_flag: Arc<AtomicBool>,
    }

    impl Handler for InputClient {
        fn stream(&mut self, _: &StreamInfo) {
            let _ = self.stream_tx.send(());
        }
        fn frame(&mut self, _: &Frame, _: Option<i64>) {}
        fn message(&mut self, message: &Message) {
            if matches!(message, Message::CursorClick { .. }) {
                let _ = self.click_tx.send(message.clone());
            }
        }
        fn closed(&mut self, reason: &str) {
            self.closed_flag.store(true, Ordering::Release);
            let _ = self.closed_tx.send(reason.to_owned());
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (cfg_tx, cfg_rx) = mpsc::channel();
    let (worker_tx, worker_rx) = mpsc::channel();
    let (stream_tx, stream_rx) = mpsc::channel();
    let (click_tx, click_rx) = mpsc::channel();
    let (closed_tx, closed_rx) = mpsc::channel();
    let closed_flag = Arc::new(AtomicBool::new(false));

    let host = Host::start(
        HostOptions {
            input_mode: InputMode::Clicks,
            listen: "127.0.0.1:0".parse().unwrap(),
            state: dir.path().join("host"),
            name: "directwire-host".into(),
            os: "linux".into(),
            features: vec![
                "video".into(),
                "input".into(),
                "cursor".into(),
                "gamepad".into(),
                BUTTON_AT.into(),
                RELATIVE_START.into(),
            ],
            pair: true,
            test_drop_one_in: None,
            wan_relay: None,
        },
        InputHost { config_tx: cfg_tx, worker_tx, link: None },
    )
    .unwrap();

    let client = Client::connect(
        Options {
            input_mode: InputMode::Clicks,
            host: host.address.to_string(),
            state: dir.path().join("client"),
            name: "directwire-viewer".into(),
            pair: true,
            display: test_display(),
            decoders: vec![MODE],
            test_drop_one_in: None,
            test_delay_lost_ms: None,
            cursor: true,
            unlock: None,
            attach_only: false,
            wan_relay: None, expect_fingerprint: None,
        },
        InputClient {
            stream_tx,
            click_tx,
            closed_tx,
            closed_flag: Arc::clone(&closed_flag),
        },
    )
    .unwrap();

    let negotiated = cfg_rx.recv_timeout(WAIT).expect("input config");
    assert_eq!(negotiated.input_mode, InputMode::Clicks);
    assert!(negotiated.button_at);
    assert!(negotiated.click_feedback);
    assert!(client.host_has_feature("input_preview_v1"));
    assert!(client.host_has_input_datagrams());
    assert!(client.host_has_gamepad());
    stream_rx.recv_timeout(WAIT).expect("stream start");

    // Part A: Repeated Event::Display(0) before PointerTo/ButtonAt must be deduped and NOT break
    // ordered preview or click receipts.
    client.send(Event::Display(0));
    client.send(Event::Display(0));
    client.send(Event::Display(0));

    let m1 = client.pointer_to_tracked(0.25, 0.5);
    let (m2, c2) = client.button_at(0.25, 0.5, Button::Left, true);
    let (m3, _) = client.button_at(0.25, 0.5, Button::Left, false);
    assert_eq!(m1, 1, "deduped Display(0) must not advance stream position");
    assert_eq!((m2, c2), (2, 2));
    assert_eq!(m3, 3);

    match worker_rx.recv_timeout(WAIT).unwrap() {
        WorkerEv::Input(Event::PointerTo { x, y }, Some(1)) => {
            assert_eq!((x, y), (0.25, 0.5));
        }
        other => panic!("expected PointerTo id 1 (no Display(0)), got {other:?}"),
    }
    match worker_rx.recv_timeout(WAIT).unwrap() {
        WorkerEv::Input(Event::ButtonAt { x, y, button: Button::Left, down: true }, Some(2)) => {
            assert_eq!((x, y), (0.25, 0.5));
        }
        other => panic!("expected ButtonAt down id 2, got {other:?}"),
    }
    match worker_rx.recv_timeout(WAIT).unwrap() {
        WorkerEv::Input(Event::ButtonAt { x, y, button: Button::Left, down: false }, Some(3)) => {
            assert_eq!((x, y), (0.25, 0.5));
        }
        other => panic!("expected ButtonAt up id 3, got {other:?}"),
    }
    assert!(
        matches!(
            click_rx.recv_timeout(WAIT).unwrap(),
            Message::CursorClick { epoch: 1, click: 2, motion: 2, .. }
        ),
        "expected intact CursorClick receipt after deduped Display(0)"
    );

    // Part B: `Client::pointer_by_fps` delivers exact cumulative aim deltas even when
    // `preview_enabled == true`.
    let fps_steps = [(3.5f32, -1.25f32), (6.5, 4.75), (-2.0, 0.5), (1.75, -0.75)];
    let expected_fps_dx: f32 = fps_steps.iter().map(|s| s.0).sum();
    let expected_fps_dy: f32 = fps_steps.iter().map(|s| s.1).sum();
    for &(dx, dy) in &fps_steps {
        client.pointer_by_fps(dx, dy);
    }
    let mut fps_dx = 0.0f32;
    let mut fps_dy = 0.0f32;
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline
        && ((fps_dx - expected_fps_dx).abs() > 1e-3 || (fps_dy - expected_fps_dy).abs() > 1e-3)
    {
        match worker_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(WorkerEv::Input(Event::PointerBy { dx, dy }, None)) => {
                fps_dx += dx;
                fps_dy += dy;
            }
            Ok(other) => panic!("unexpected event during pointer_by_fps: {other:?}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(
        (fps_dx - expected_fps_dx).abs() < 1e-3 && (fps_dy - expected_fps_dy).abs() < 1e-3,
        "pointer_by_fps delta mismatch: got ({fps_dx}, {fps_dy}), expected ({expected_fps_dx}, {expected_fps_dy})"
    );

    // Part C: Hold the serial worker, blast a 500-event PointerBy burst, release, and assert
    // 0 disconnects + coalescing + exact summed displacement.
    client.send(Event::Text("hold_worker".into()));
    let release_worker = match worker_rx.recv_timeout(WAIT).expect("worker held") {
        WorkerEv::Held(tx) => tx,
        other => panic!("expected worker hold barrier, got {other:?}"),
    };

    const BURST_EVENTS: usize = 500;
    const STEP_DX: f32 = 1.25;
    const STEP_DY: f32 = -0.5;
    for _ in 0..BURST_EVENTS {
        client.send(Event::PointerBy { dx: STEP_DX, dy: STEP_DY });
    }
    client.send(Event::Text("burst_done".into()));

    // Let the burst land in the worker queue while the worker thread is held so coalescing kicks in.
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        !closed_flag.load(Ordering::Acquire) && client.close_code().is_none(),
        "500-event PointerBy burst must not disconnect client"
    );
    release_worker.send(()).unwrap();

    let mut burst_dx = 0.0f32;
    let mut burst_dy = 0.0f32;
    let mut burst_callbacks = 0usize;
    loop {
        match worker_rx.recv_timeout(WAIT).expect("burst drain") {
            WorkerEv::Input(Event::PointerBy { dx, dy }, _) => {
                burst_dx += dx;
                burst_dy += dy;
                burst_callbacks += 1;
            }
            WorkerEv::Input(Event::Text(s), None) if s == "burst_done" => break,
            WorkerEv::Input(Event::Display(0), _) => {
                panic!("redundant Display(0) leaked to host worker");
            }
            other => panic!("unexpected event during burst drain: {other:?}"),
        }
    }
    let expected_burst_dx = BURST_EVENTS as f32 * STEP_DX;
    let expected_burst_dy = BURST_EVENTS as f32 * STEP_DY;
    assert!(
        (burst_dx - expected_burst_dx).abs() < 1e-2
            && (burst_dy - expected_burst_dy).abs() < 1e-2,
        "coalesced burst sum mismatch: got ({burst_dx}, {burst_dy}), expected ({expected_burst_dx}, {expected_burst_dy})"
    );
    assert!(
        burst_callbacks < BURST_EVENTS,
        "expected PointerBy coalescing to reduce {BURST_EVENTS} events, got {burst_callbacks} callbacks"
    );
    assert!(
        !closed_flag.load(Ordering::Acquire) && closed_rx.try_recv().is_err(),
        "expected 0 disconnects during 500-event burst"
    );

    // Part D: `Event::Gamepad` button press -> analog moves -> release must deliver the exact
    // final released state with zero stale reliable-stream overwrite.
    let gp = |flags: u8, buttons: u16, lt: f32, lx: f32, ly: f32| Event::Gamepad {
        pad: 0,
        flags,
        buttons,
        left_trigger: lt,
        right_trigger: 0.0,
        left_x: lx,
        left_y: ly,
        right_x: 0.0,
        right_y: 0.0,
    };

    let gp_connect = gp(GAMEPAD_FLAG_CONNECTED, 0x0000, 0.0, 0.0, 0.0);
    let gp_press = gp(GAMEPAD_FLAG_CONNECTED, 0x1000, 0.0, 0.0, 0.0);
    let gp_analog_1 = gp(GAMEPAD_FLAG_CONNECTED, 0x1000, 0.5, 0.5, -0.25);
    let gp_analog_2 = gp(GAMEPAD_FLAG_CONNECTED, 0x1000, 0.85, 0.9, -0.75);
    let gp_release = gp(GAMEPAD_FLAG_CONNECTED, 0x0000, 0.0, 0.125, 0.0);

    // Send connect -> press -> analog moves, allow the live analog datagrams to land, then
    // release back-to-back to stress the datagram vs. reliable-stream ordering race.
    client.send(gp_connect);
    client.send(gp_press.clone());
    client.send(gp_analog_1);
    client.send(gp_analog_2.clone());
    std::thread::sleep(Duration::from_millis(10));
    client.send(gp_release.clone());
    client.send(Event::Text("gamepad_done".into()));

    let mut gamepad_events = Vec::new();
    let mut saw_done = false;
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline && (!saw_done || gamepad_events.last() != Some(&gp_release)) {
        match worker_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(WorkerEv::Input(ev @ Event::Gamepad { .. }, None)) => gamepad_events.push(ev),
            Ok(WorkerEv::Input(Event::Text(s), None)) if s == "gamepad_done" => saw_done = true,
            Ok(other) => panic!("unexpected event during gamepad sequence: {other:?}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Wait briefly after the sentinel to ensure no late stale stream event overwrites final state.
    while let Ok(WorkerEv::Input(ev @ Event::Gamepad { .. }, None)) =
        worker_rx.recv_timeout(Duration::from_millis(60))
    {
        gamepad_events.push(ev);
    }

    assert!(saw_done, "gamepad sentinel never arrived");
    assert!(
        gamepad_events.iter().any(|e| matches!(e, Event::Gamepad { buttons: 0x1000, .. })),
        "button press never observed: {gamepad_events:?}"
    );
    assert!(
        gamepad_events
            .iter()
            .any(|e| matches!(e, Event::Gamepad { buttons: 0x1000, left_x, .. } if *left_x > 0.7)),
        "analog move while pressed never observed: {gamepad_events:?}"
    );
    assert_eq!(
        gamepad_events.last(),
        Some(&gp_release),
        "final gamepad state overwritten or mismatched: {gamepad_events:?}"
    );
    // Confirm transport-only FLAG_BUTTON_EDGE was stripped before reaching InputBackend.
    for ev in &gamepad_events {
        if let Event::Gamepad { flags, .. } = ev {
            assert_eq!(flags & media::FLAG_BUTTON_EDGE, 0, "FLAG_BUTTON_EDGE leaked: {ev:?}");
        }
    }

    client.close();
    host.stop();
}

/// Test 5 (Apple): End-to-end 150-frame (1.5 s) 48 kHz stereo sine wave encoded via
/// `remoteman-audio`, packed with `remoteman_proto::media::Packet::pack_red` (exact host wire
/// format), subjected to 10% packet loss (every 10th packet) + 3 ms out-of-order adjacent packet
/// swaps, and decoded through the `rm_audio_jitter_push` / `rm_audio_jitter_pull` C FFI.
#[cfg(target_vendor = "apple")]
#[test]
fn wan_audio_red_end_to_end_via_proto_and_apple_jitter_ffi() {
    use remoteman_audio::{Channels, Encoder, FRAME_SAMPLES, FRAME_US, SAMPLE_RATE};
    use remoteman_core::sound_decode::{
        RmAudioJitterStats, rm_audio_jitter_free, rm_audio_jitter_get_stats, rm_audio_jitter_new,
        rm_audio_jitter_pull, rm_audio_jitter_push, rm_audio_jitter_reset,
    };

    const TOTAL_FRAMES: usize = 150; // 1.5 s at 10 ms/frame
    const CHANNELS: usize = 2;
    const FREQ_L: f64 = 440.0;
    const FREQ_R: f64 = 660.0;
    const AMP: f32 = 0.45;
    const BASE_OWD_US: u64 = 16_000;

    let mut encoder = Encoder::new(Channels::Stereo).expect("stereo Opus encoder");
    let mut opus_packets = Vec::with_capacity(TOTAL_FRAMES);
    for f in 0..TOTAL_FRAMES {
        let mut pcm = vec![0.0f32; FRAME_SAMPLES * CHANNELS];
        for s in 0..FRAME_SAMPLES {
            let sample_idx = (f * FRAME_SAMPLES + s) as f64;
            let t = sample_idx / f64::from(SAMPLE_RATE);
            pcm[s * CHANNELS] = AMP * (2.0 * std::f64::consts::PI * FREQ_L * t).sin() as f32;
            pcm[s * CHANNELS + 1] = AMP * (2.0 * std::f64::consts::PI * FREQ_R * t).sin() as f32;
        }
        opus_packets.push(encoder.encode(&pcm).expect("Opus encode"));
    }

    // Build exact host wire packets via `remoteman_proto::media::Packet::pack_red` and round-trip
    // through `write_with_flags` -> `parse_with_flags`.
    let mut wire_packets: Vec<(u32, u8, Vec<u8>)> = Vec::with_capacity(TOTAL_FRAMES);
    for seq in 0..TOTAL_FRAMES {
        let (pkt, extra_flags) = if seq == 0 {
            (
                Packet {
                    kind: KIND_SOUND,
                    start: true,
                    seq: 0,
                    time_us: 0,
                    data: opus_packets[0].clone(),
                },
                0u8,
            )
        } else {
            let red_payload = Packet::pack_red(&opus_packets[seq - 1], &opus_packets[seq])
                .expect("stereo Opus RED payload fits in u16");
            (
                Packet {
                    kind: KIND_SOUND,
                    start: false,
                    seq: seq as u32,
                    time_us: seq as u64 * FRAME_US,
                    data: red_payload,
                },
                media::FLAG_RED,
            )
        };
        let wire = pkt.write_with_flags(extra_flags);
        let (parsed, flags) = Packet::parse_with_flags(&wire).expect("parse sound wire");
        assert_eq!(parsed.seq, seq as u32);
        wire_packets.push((parsed.seq, flags, parsed.data));
    }

    // Drop every 10th packet (`seq % 10 == 5` => exactly 15 dropped packets, 10% loss) AND swap
    // adjacent pairs (`seq % 10 == 2` delayed +13 ms so `seq + 1` arrives 3 ms ahead of `seq`).
    let mut arrivals: Vec<(u64, u32, u8, Vec<u8>)> = Vec::with_capacity(TOTAL_FRAMES);
    let mut dropped_count = 0usize;
    let mut swapped_pairs = 0usize;
    for (seq, flags, data) in wire_packets {
        if seq % 10 == 5 {
            dropped_count += 1;
            continue;
        }
        let nominal_us = u64::from(seq) * FRAME_US + BASE_OWD_US;
        let arrival_us = if seq >= 10 && seq % 10 == 2 {
            swapped_pairs += 1;
            // Packet `seq` arrives 13 ms late = 3 ms AFTER `seq + 1` (which arrives at +10 ms).
            nominal_us + 13_000
        } else {
            nominal_us
        };
        arrivals.push((arrival_us, seq, flags, data));
    }
    assert_eq!(dropped_count, 15, "expected exact 10% (15/150) packet loss");
    assert_eq!(swapped_pairs, 14, "expected 14 adjacent 3 ms out-of-order swaps");
    arrivals.sort_by_key(|&(arr_us, seq, _, _)| (arr_us, seq));

    // Confirm out-of-order arrivals actually occur in the sorted arrival stream.
    let ooo_arrivals = arrivals
        .windows(2)
        .filter(|w| w[1].1 < w[0].1 && w[1].0 - w[0].0 == 3_000)
        .count();
    assert_eq!(ooo_arrivals, swapped_pairs);

    // Drive `rm_audio_jitter_new` (30 ms / 3-frame min depth absorbs 13 ms swap jitter with zero
    // late drops) -> `rm_audio_jitter_push` -> `rm_audio_jitter_pull` on a 10 ms render cadence.
    let jb = rm_audio_jitter_new(CHANNELS as u8, 3);
    assert!(!jb.is_null(), "failed to create stereo AudioJitter");

    let mut next_pkt = 0usize;
    let mut pull_buf = vec![0.0f32; FRAME_SAMPLES * CHANNELS];
    let mut rendered_pcm: Vec<f32> = Vec::with_capacity((TOTAL_FRAMES + 4) * FRAME_SAMPLES * CHANNELS);

    // Pull once every 10 ms starting at `BASE_OWD_US` until all 150 frames have played out.
    let total_ticks = TOTAL_FRAMES + 2; // 2 ticks initial fill before playout starts at tick 2
    for tick in 0..total_ticks {
        let now_us = BASE_OWD_US + tick as u64 * FRAME_US;
        while next_pkt < arrivals.len() && arrivals[next_pkt].0 <= now_us {
            let (arr_us, seq, flags, ref data) = arrivals[next_pkt];
            // SAFETY: `jb` is a live handle from `rm_audio_jitter_new` and `data` is valid for `data.len()`.
            unsafe {
                rm_audio_jitter_push(jb, seq, flags, data.as_ptr(), data.len(), arr_us);
            }
            next_pkt += 1;
        }
        // SAFETY: `jb` is valid and `pull_buf` holds `FRAME_SAMPLES * CHANNELS` f32 samples.
        let written = unsafe { rm_audio_jitter_pull(jb, pull_buf.as_mut_ptr(), FRAME_SAMPLES) };
        assert_eq!(written, FRAME_SAMPLES);
        rendered_pcm.extend_from_slice(&pull_buf);
    }
    assert_eq!(next_pkt, arrivals.len(), "all surviving packets must have been pushed");

    let mut stats = RmAudioJitterStats::default();
    // SAFETY: `jb` and `&mut stats` are valid non-null pointers.
    unsafe { rm_audio_jitter_get_stats(jb, &mut stats) };

    assert_eq!(stats.red_recovered, 15, "expected exact 15 RED recoveries: {stats:?}");
    assert_eq!(stats.concealed, 0, "expected 0 PLC concealed frames: {stats:?}");
    assert_eq!(stats.dropped, 0, "expected 0 dropped/late packets: {stats:?}");
    assert_eq!(stats.played, TOTAL_FRAMES as u64, "expected all 150 frames played: {stats:?}");

    // Verify clean high-SNR reconstructed stereo sine wave across every 10 ms frame in steady
    // state (frames 10..145, covering all RED recoveries and OOO swaps) AND bounded sample-to-sample
    // slope (confirming zero clicks/discontinuities even while micro-resampling gently centers
    // occupancy around target depth).
    for (ch, freq) in [(0usize, FREQ_L), (1usize, FREQ_R)] {
        let omega = 2.0 * std::f64::consts::PI * freq / f64::from(SAMPLE_RATE);
        let max_expected_step = (2.0 * std::f64::consts::PI * freq * f64::from(AMP)
            / f64::from(SAMPLE_RATE)) as f32
            * 1.75;
        let mut min_frame_snr_db = f64::INFINITY;
        let mut worst_step = 0.0f32;
        let mut min_amp = f64::INFINITY;

        for f in 10..145 {
            let start = f * FRAME_SAMPLES;
            let end = start + FRAME_SAMPLES;
            let n = FRAME_SAMPLES as f64;
            let mut sum_cos = 0.0f64;
            let mut sum_sin = 0.0f64;
            for i in start..end {
                let y = rendered_pcm[i * CHANNELS + ch];
                if i > start {
                    let prev = rendered_pcm[(i - 1) * CHANNELS + ch];
                    worst_step = worst_step.max((y - prev).abs());
                }
                let phase = omega * ((i - start) as f64);
                sum_cos += f64::from(y) * phase.cos();
                sum_sin += f64::from(y) * phase.sin();
            }
            let a = 2.0 * sum_cos / n;
            let b = 2.0 * sum_sin / n;
            let amp = (a * a + b * b).sqrt();
            min_amp = min_amp.min(amp);
            let sig_power = 0.5 * (a * a + b * b);
            let mut err_power = 0.0f64;
            for i in start..end {
                let y = f64::from(rendered_pcm[i * CHANNELS + ch]);
                let phase = omega * ((i - start) as f64);
                let err = y - (a * phase.cos() + b * phase.sin());
                err_power += err * err;
            }
            err_power /= n;
            let snr_db = 10.0 * (sig_power / err_power.max(1e-12)).log10();
            min_frame_snr_db = min_frame_snr_db.min(snr_db);
        }

        // Also check global phase-coherent SNR once micro-resampler has settled in passthrough
        // (frames 90..145 = 550 ms continuous window spanning 6 RED recoveries + 5 OOO swaps).
        let g_start = 90 * FRAME_SAMPLES;
        let g_end = 145 * FRAME_SAMPLES;
        let gn = (g_end - g_start) as f64;
        let (mut gcos, mut gsin) = (0.0f64, 0.0f64);
        for i in g_start..g_end {
            let y = f64::from(rendered_pcm[i * CHANNELS + ch]);
            let phase = omega * (i as f64);
            gcos += y * phase.cos();
            gsin += y * phase.sin();
        }
        let ga = 2.0 * gcos / gn;
        let gb = 2.0 * gsin / gn;
        let g_sig = 0.5 * (ga * ga + gb * gb);
        let mut g_err = 0.0f64;
        for i in g_start..g_end {
            let y = f64::from(rendered_pcm[i * CHANNELS + ch]);
            let phase = omega * (i as f64);
            let e = y - (ga * phase.cos() + gb * phase.sin());
            g_err += e * e;
        }
        g_err /= gn;
        let settled_global_snr_db = 10.0 * (g_sig / g_err.max(1e-12)).log10();

        assert!(
            min_amp > 0.35,
            "channel {ch} ({freq} Hz) min frame amplitude too low: {min_amp:.3}"
        );
        assert!(
            min_frame_snr_db > 25.0,
            "channel {ch} ({freq} Hz) worst 10 ms frame SNR too low: {min_frame_snr_db:.2} dB"
        );
        assert!(
            settled_global_snr_db > 25.0,
            "channel {ch} ({freq} Hz) settled 550 ms global SNR too low: {settled_global_snr_db:.2} dB"
        );
        assert!(
            worst_step <= max_expected_step,
            "channel {ch} ({freq} Hz) click/discontinuity detected: max step {worst_step:.4} > {max_expected_step:.4}"
        );
    }

    // SAFETY: clean reset and free of valid `AudioJitter` handle.
    unsafe {
        rm_audio_jitter_reset(jb);
        rm_audio_jitter_get_stats(jb, &mut stats);
        assert_eq!(stats.queued_frames, 0);
        rm_audio_jitter_free(jb);
    }
}

/// Test 6: 32 ms WAN gaming tuning, Tailnet MTU pinning + `TransportTelemetry`, adaptive FEC
/// escalation, `HostClock` RTT percentile/jitter tracking under ±6 ms jitter + 40 ppm drift, and
/// live `LostDatagram` -> `HostHandler::lost` -> `Link::send_recovery_frame` recovery without I-frame.
#[test]
fn wan_recovery_tuning_cc_and_clock_policy_for_32ms_gaming() {
    // 1. Tailnet / VPN IP detection and MTU payload sizing across path classes.
    assert!(is_tailnet_or_vpn_ip("100.64.0.1".parse::<IpAddr>().unwrap()));
    assert!(is_tailnet_or_vpn_ip("100.100.42.9".parse::<IpAddr>().unwrap()));
    assert!(is_tailnet_or_vpn_ip("fd7a:115c:a1e0::42".parse::<IpAddr>().unwrap()));
    assert!(is_tailnet_or_vpn_ip("::ffff:100.80.1.2".parse::<IpAddr>().unwrap()));
    assert!(!is_tailnet_or_vpn_ip("192.168.1.20".parse::<IpAddr>().unwrap()));
    assert_eq!(safe_max_datagram_payload(false, true), 1156);
    assert_eq!(safe_max_datagram_payload(true, false), 1140);
    assert_eq!(safe_max_datagram_payload(false, false), 1400);

    // 2. Fixed-1200 Tailnet QUIC MTU pinning + live `GamingCc` `TransportTelemetry`.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let server_id = Identity::generate().unwrap();
        let client_id = Identity::generate().unwrap();
        let trust = Arc::new(Trust::in_memory());
        trust.set_pairing(true);
        let server_tel = Arc::new(TransportTelemetry::new());
        let client_tel = Arc::new(TransportTelemetry::new());

        let (server_ep, _) = listen_with_options(
            "127.0.0.1:0".parse().unwrap(),
            &server_id,
            trust,
            None,
            true, // Tailnet fixed_mtu_1200 pinning
            Some(Arc::clone(&server_tel)),
        )
        .unwrap();
        let addr = server_ep.local_addr().unwrap();

        let (server_conn, (_client_ep, client_conn, _)) = tokio::join!(
            async { server_ep.accept().await.unwrap().await.unwrap() },
            async {
                connect_with_telemetry(addr, &client_id, Expect::Anyone, Arc::clone(&client_tel))
                    .await
                    .unwrap()
            }
        );

        let srv_max = server_conn.max_datagram_size().expect("datagrams enabled");
        assert!(
            (1156..=1200).contains(&srv_max),
            "Tailnet fixed-1200 server max_datagram_size out of bounds: {srv_max}"
        );
        // Send a short burst of 1156 B datagrams to populate GamingCc telemetry on the server side.
        let mut recv_task = tokio::spawn({
            let cc = client_conn.clone();
            async move {
                let mut count = 0usize;
                while count < 20 {
                    if cc.read_datagram().await.is_ok() {
                        count += 1;
                    } else {
                        break;
                    }
                }
                count
            }
        });
        for i in 0..20u8 {
            server_conn.send_datagram(vec![i; 1156].into()).unwrap();
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let received = tokio::time::timeout(WAIT, &mut recv_task).await.unwrap().unwrap();
        assert_eq!(received, 20);
        // Wait briefly for QUIC ACKs to update `GamingCc` telemetry.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut snap = server_tel.snapshot();
        while tokio::time::Instant::now() < deadline
            && (snap.acked_bytes < 20_000 || snap.min_rtt_us == 0 || snap.estimated_bps == 0)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
            snap = server_tel.snapshot();
        }
        assert_eq!(snap.current_mtu, 1200);
        assert!(snap.acked_bytes >= 20_000, "expected server ACKed bytes: {snap:?}");
        assert!(snap.cwnd_bytes > 0 && snap.min_rtt_us > 0 && snap.estimated_bps > 0, "{snap:?}");
        client_conn.close(0u32.into(), b"done");
        server_conn.close(0u32.into(), b"done");
    });

    // 3. Adaptive FEC policy escalation for 32 ms gaming under 0%, 0.2%, and 1.5% bursty loss.
    let clean_gaming = recommend_fec(32_000, 0, 0, true);
    assert_eq!(clean_gaming, FecPolicy { stride: 4, group_size: 10 });
    let mod_nongaming = recommend_fec(32_000, 2_000, 0, false);
    assert_eq!(mod_nongaming, FecPolicy { stride: 4, group_size: 10 });
    let mod_gaming = recommend_fec(32_000, 2_000, 0, true);
    assert_eq!(mod_gaming, FecPolicy { stride: 4, group_size: 6 });
    let heavy_gaming = recommend_fec(32_000, 15_000, 0, true);
    assert_eq!(heavy_gaming, FecPolicy { stride: 4, group_size: 5 });

    // Confirm heavy-loss policy (stride=4, group=5 -> 20 data + 4 parity per block) repairs TWO
    // distinct 4-packet consecutive micro-bursts inside a single 60 KB frame cleanly.
    let big_frame = ProtoFrame {
        key: true,
        recovery: false,
        epoch: 1,
        number: 0,
        capture_us: 1_000,
        data: deterministic_payload(0x6000, 60_000),
    };
    let dgrams = fragment_with_interleaved_parity(
        1156,
        &big_frame,
        heavy_gaming.stride,
        heavy_gaming.group_size,
    );
    let mut r = Reassembler::new();
    r.reset(1);
    let mut recovered = None;
    for (idx, pkt) in dgrams.into_iter().enumerate() {
        // Drop 4 consecutive packets in block 0 (indices 3..7) AND 4 in block 1 (indices 27..31).
        if (3..7).contains(&idx) || (27..31).contains(&idx) {
            continue;
        }
        if let Some(frame) = r.push(&pkt).unwrap() {
            recovered = Some(frame);
        }
    }
    assert_eq!(recovered.as_ref(), Some(&big_frame));
    assert_eq!(r.stats().repaired, 8);

    // 4. `HostClock` RTT percentile/jitter stats under 32 ms ± 6 ms jitter + 40 ppm host drift.
    let mut clock = HostClock::new();
    let mut jitter_pattern_us = [0i64; 16];
    for (i, slot) in jitter_pattern_us.iter_mut().enumerate() {
        // Deterministic symmetric ±6 ms distribution around 32 ms.
        *slot = match i % 8 {
            0 => -6_000,
            1 => -4_000,
            2 => -2_000,
            3 => 0,
            4 => 1_000,
            5 => 3_000,
            6 => 5_000,
            _ => 6_000,
        };
    }
    let start_offset = 10_000_000i64;
    let mut last_back_us = 0u64;
    for i in 0..120u64 {
        let sent_us = i * 1_000_000;
        let rtt_us = (32_000i64 + jitter_pattern_us[(i as usize) % jitter_pattern_us.len()]) as u64;
        let mid_us = sent_us + rtt_us / 2;
        let host_us = (start_offset + mid_us as i64 + (mid_us as f64 * 40.0 / 1e6) as i64) as u64;
        clock.pong(sent_us, sent_us + rtt_us, host_us);
        last_back_us = sent_us + rtt_us;
    }
    let rstats = clock.rtt_stats();
    assert_eq!(rstats.samples, RTT_RING_CAPACITY as u32);
    assert_eq!(rstats.min_us, 26_000);
    assert!((31_000..=33_000).contains(&rstats.p50_us), "unexpected p50: {rstats:?}");
    assert_eq!(rstats.p95_us, 38_000);
    assert!(rstats.jitter_us > 1_000, "expected non-trivial RFC 3550 jitter: {rstats:?}");
    let true_offset =
        start_offset + (last_back_us as f64 * 40.0 / 1e6) as i64;
    let offset_err = (clock.offset_us().unwrap() - true_offset).abs();
    assert!(offset_err < 2_500, "clock offset drifted by {offset_err} us");

    // 5. Live `LostDatagram` -> `HostHandler::lost` -> `Link::send_recovery_frame` recovery
    // without requiring a heavy keyframe.
    struct RecoveryHost {
        link_tx: mpsc::Sender<Link>,
        lost_tx: mpsc::Sender<(u32, u32)>,
        keyframe_calls: Arc<Mutex<u32>>,
        link: Option<Link>,
        recovery_payload: Vec<u8>,
        sent_recovery: bool,
    }

    impl HostHandler for RecoveryHost {
        fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
            let _ = self.link_tx.send(link.clone());
            self.link = Some(link);
            Ok(test_accept())
        }
        fn keyframe(&mut self) {
            *self.keyframe_calls.lock().unwrap() += 1;
        }
        fn lost(&mut self, first: u32, last: u32) {
            let _ = self.lost_tx.send((first, last));
            // Real encoders emit a single recovery frame per loss even if both `KIND_LOST`
            // (unreliable datagram) and `Message::Lost` (reliable control fallback) arrive before
            // the recovery frame increments the host's answered counter.
            if !self.sent_recovery
                && let Some(link) = &self.link
            {
                self.sent_recovery = true;
                let ts = link.now_us();
                link.send_recovery_frame(&self.recovery_payload, ts);
            }
        }
        fn input(&mut self, _: Event) {}
        fn left(&mut self) {
            self.link = None;
        }
    }

    struct RecoveryClient {
        stream_tx: mpsc::Sender<()>,
        frame_tx: mpsc::Sender<Frame>,
    }

    impl Handler for RecoveryClient {
        fn stream(&mut self, _: &StreamInfo) {
            let _ = self.stream_tx.send(());
        }
        fn frame(&mut self, frame: &Frame, _: Option<i64>) {
            let _ = self.frame_tx.send(frame.clone());
        }
        fn closed(&mut self, _: &str) {}
    }

    let dir = tempfile::tempdir().unwrap();
    let (link_tx, link_rx) = mpsc::channel();
    let (lost_tx, lost_rx) = mpsc::channel();
    let (stream_tx, stream_rx) = mpsc::channel();
    let (frame_tx, frame_rx) = mpsc::channel();
    let keyframe_calls = Arc::new(Mutex::new(0u32));
    let recovery_payload = deterministic_payload(0x7001, 200);

    let host = Host::start(
        HostOptions {
            input_mode: InputMode::Legacy,
            listen: "127.0.0.1:0".parse().unwrap(),
            state: dir.path().join("host"),
            name: "recovery-host".into(),
            os: "linux".into(),
            features: vec!["video".into(), "input".into()],
            pair: true,
            test_drop_one_in: None,
            wan_relay: None,
        },
        RecoveryHost {
            link_tx,
            lost_tx,
            keyframe_calls: Arc::clone(&keyframe_calls),
            link: None,
            recovery_payload: recovery_payload.clone(),
            sent_recovery: false,
        },
    )
    .unwrap();

    // `test_drop_one_in: Some(3)`:
    // - Small 200 B frames (1 data + 1 parity = 2 datagrams) NEVER lose both datagrams -> always
    //   arrive intact or parity-repaired!
    // - A 12 KB frame (~10 fragments) loses >= 3 fragments in one group -> guaranteed unrepairable
    //   loss triggering `LostDatagram` -> `HostHandler::lost` -> `send_recovery_frame`!
    let client = Client::connect(
        Options {
            input_mode: InputMode::Legacy,
            host: host.address.to_string(),
            state: dir.path().join("client"),
            name: "recovery-viewer".into(),
            pair: true,
            display: test_display(),
            decoders: vec![MODE],
            test_drop_one_in: Some(3),
            test_delay_lost_ms: None,
            cursor: false,
            unlock: None,
            attach_only: false,
            wan_relay: None, expect_fingerprint: None,
        },
        RecoveryClient { stream_tx, frame_tx },
    )
    .unwrap();

    let link = link_rx.recv_timeout(WAIT).unwrap();
    stream_rx.recv_timeout(WAIT).unwrap();

    // Frame 0: small keyframe (always delivered, clears `need_key`).
    let f0_data = deterministic_payload(0x7000, 200);
    assert!(link.send_frame(&f0_data, true, link.now_us()));
    let got_f0 = frame_rx.recv_timeout(WAIT).expect("frame 0 keyframe");
    assert!(got_f0.key);
    assert_eq!(got_f0.data, f0_data);

    // Frame 1: 12 KB P-frame (loses >= 3 datagrams under 1-in-3 drops -> unrepairable).
    let f1_lost = deterministic_payload(0x7002, 12_000);
    assert!(link.send_frame(&f1_lost, false, link.now_us()));
    // Frame 2: small P-frame completes -> evicts incomplete Frame 1 -> emits `LostDatagram(1, 1)`.
    let f2_trigger = deterministic_payload(0x7003, 200);
    assert!(link.send_frame(&f2_trigger, false, link.now_us()));

    // Host receives `lost(1, 1)` (NOT `keyframe()`) and responds with a recovery frame.
    let (first, last) = lost_rx.recv_timeout(WAIT).expect("HostHandler::lost");
    assert_eq!(first, 1);
    assert!(last >= 1);
    assert_eq!(*keyframe_calls.lock().unwrap(), 0, "lost() should recover without full keyframe");

    // Client receives the recovery frame (`recovery == true && !key`) and unfreezes cleanly.
    let got_recovery = frame_rx.recv_timeout(WAIT).expect("recovery frame");
    assert!(got_recovery.recovery && !got_recovery.key, "expected recovery frame: {got_recovery:?}");
    assert_eq!(got_recovery.data, recovery_payload);

    // Subsequent normal P-frame decodes immediately with no keyframe required.
    let f_after = deterministic_payload(0x7004, 200);
    assert!(link.send_frame(&f_after, false, link.now_us()));
    let got_after = frame_rx.recv_timeout(WAIT).expect("post-recovery P-frame");
    assert!(!got_after.key && !got_after.recovery);
    assert_eq!(got_after.data, f_after);

    client.close();
    host.stop();
}
