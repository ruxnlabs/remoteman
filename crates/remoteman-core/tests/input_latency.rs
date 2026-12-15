//! Loopback from Client::send to HostHandler::input, with no display or input injection.
//! cargo test --release -p remoteman-core --test input_latency -- --ignored --nocapture
//! RM_INPUT_LOSS=0 routes through the UDP forwarder, 1 also drops one client datagram
//! every four rounds. QUIC is opaque, so a dropped datagram may carry no input.
//! RM_INPUT_AIM=1 measures position at the button transition during a reversal.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use remoteman_core::host::{Accept, ClickSample, ClientInfo, Host, HostHandler, HostOptions, InputStamp, Link};
use remoteman_core::{Button, Chroma, Client, Codec, Display, Event, Frame, Handler, Mode, Options, StreamInfo};

const MODE: Mode = Mode {
    codec: Codec::Hevc,
    chroma: Chroma::C420,
    depth: 8,
};
const ROUNDS: usize = 400;

struct Forwarder {
    address: SocketAddr,
    socket: UdpSocket,
    loss: bool,
    scheduled: usize,
    armed: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<usize>>,
}

impl Forwarder {
    fn from_env(host: SocketAddr) -> Option<Self> {
        let loss = match std::env::var("RM_INPUT_LOSS") {
            Err(std::env::VarError::NotPresent) => return None,
            Ok(value) if value == "0" => false,
            Ok(value) if value == "1" => true,
            _ => panic!("RM_INPUT_LOSS must be 0 or 1"),
        };
        assert_eq!(host.ip(), Ipv4Addr::LOCALHOST);
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = socket.local_addr().unwrap();
        let udp = socket.try_clone().unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        udp.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
        let armed = Arc::new(AtomicBool::new(false));
        let drop_next = Arc::clone(&armed);
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut client = None;
            let mut dropped = 0;
            let mut buf = [0; 65536];
            loop {
                assert!(Instant::now() < deadline, "UDP forwarder timed out");
                let (len, from) = udp.recv_from(&mut buf).unwrap();
                if from == address {
                    return dropped;
                }
                let to = if from == host {
                    let Some(peer) = client else { continue };
                    peer
                } else {
                    if from.ip() != Ipv4Addr::LOCALHOST || *client.get_or_insert(from) != from {
                        continue;
                    }
                    if drop_next.swap(false, Ordering::Relaxed) {
                        dropped += 1;
                        continue;
                    }
                    host
                };
                udp.send_to(&buf[..len], to).unwrap();
            }
        });
        Some(Self {
            address,
            socket,
            loss,
            scheduled: 0,
            armed,
            worker: Some(worker),
        })
    }

    fn before_send(&mut self, round: usize, group: &str) {
        // Alternate plain key and button presses, leaving the pointer pairs intact.
        if self.loss && matches!((round % 8, group), (2, "key.down") | (6, "button.down") | (2 | 6, "move")) {
            self.scheduled += 1;
            self.armed.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        // Wake the blocking receive even if a measurement assertion failed.
        let _ = self.socket.send_to(&[0], self.address);
        match self.worker.take().unwrap().join() {
            Ok(dropped) => println!(
                "RM_INPUT_LOSS={} scheduled={} dropped={dropped} client->host UDP datagrams (may contain no input)",
                u8::from(self.loss),
                self.scheduled
            ),
            Err(err) if !thread::panicking() => std::panic::resume_unwind(err),
            Err(_) => {}
        }
    }
}

struct Sink(mpsc::Sender<(Instant, Event)>);

impl HostHandler for Sink {
    fn connected(&mut self, _: &ClientInfo, _: Link) -> Result<Accept, String> {
        Ok(Accept {
            mode: MODE,
            width: 1280,
            height: 720,
            refresh: 60,
            colour: "bt709".into(),
            sdr_white: 0,
            peak: 0,
        })
    }

    fn keyframe(&mut self) {}

    fn input(&mut self, event: Event) {
        let received = Instant::now();
        let _ = self.0.send((received, event));
    }

    fn left(&mut self) {}
}

struct NoopClient;
impl Handler for NoopClient {
    fn stream(&mut self, _: &StreamInfo) {}
    fn frame(&mut self, _: &Frame, _: Option<i64>) {}
    fn closed(&mut self, _: &str) {}
}

fn sequence(round: usize) -> [(&'static str, Event); 13] {
    use Event::{Button as Click, Key, PointerTo};
    let usage = 0x04 + (round % 26) as u16; // HID A-Z
    let shift = if round % 2 == 0 { 0xe1 } else { 0xe5 };
    let button = [Button::Left, Button::Right, Button::Middle][round % 3];
    let x = (round + 1) as f32 / (ROUNDS + 1) as f32;
    [
        ("key.down", Key { usage, down: true }),
        ("key.up", Key { usage, down: false }),
        ("modifier.down", Key { usage: shift, down: true }),
        ("shifted.down", Key { usage, down: true }),
        ("autorepeat", Key { usage, down: true }),
        ("shifted.up", Key { usage, down: false }),
        ("modifier.up", Key { usage: shift, down: false }),
        ("button.down", Click { button, down: true }),
        ("button.up", Click { button, down: false }),
        ("pointer", PointerTo { x, y: 0.25 }),
        ("pointer+button.down", Click { button, down: true }),
        ("pointer", PointerTo { x, y: 0.75 }),
        ("pointer+button.up", Click { button, down: false }),
    ]
}

fn loopback(dir: &tempfile::TempDir, handler: impl HostHandler, cursor: bool) -> (Host, Client, Option<Forwarder>) {
    let mut features = vec!["video".into(), "input".into()];
    if cursor { features.push("cursor".into()); }
    let host = Host::start(
        HostOptions {
            listen: "127.0.0.1:0".parse().unwrap(),
            state: dir.path().join("host"),
            name: "test-host".into(),
            os: if cursor { "windows" } else { "test" }.into(),
            features,
            pair: true,
            test_drop_one_in: None,
            wan_relay: None,
        },
        handler,
    )
    .unwrap();
    let forwarder = Forwarder::from_env(host.address);
    let address = forwarder.as_ref().map_or(host.address, |f| f.address);
    let client = Client::connect(
        Options {
            host: address.to_string(),
            state: dir.path().join("client"),
            pair: true,
            name: "test-client".into(),
            display: Display {
                width: 1280,
                height: 720,
                scale: 1.0,
                refresh: 60,
                placement: Default::default(),
                hdr: false,
                headroom: 0.0,
            },
            decoders: vec![MODE],
            test_drop_one_in: None,
            test_delay_lost_ms: None,
            cursor,
            unlock: None,
            attach_only: false,
            wan_relay: None,
        },
        NoopClient,
    )
    .unwrap();
    (host, client, forwarder)
}

/// One local QUIC session, without a desktop. The synthetic clock lets the
/// test hold the handler until the reader has actually queued the next input.
#[test]
fn input_timestamps() {
    use std::sync::{OnceLock, atomic::AtomicI64};
    const TIMEOUT: Duration = Duration::from_secs(5);
    static TICKS: AtomicI64 = AtomicI64::new(1);
    static OBSERVE: OnceLock<mpsc::Sender<i64>> = OnceLock::new();
    fn tick() -> i64 {
        let t = TICKS.fetch_add(1, Ordering::SeqCst);
        let _ = OBSERVE.get().unwrap().send(t);
        t
    }

    struct Measured {
        pending: Option<InputStamp>,
        events: mpsc::Sender<(Option<InputStamp>, Event, bool)>,
        resume: mpsc::Receiver<()>,
    }
    impl HostHandler for Measured {
        fn connected(&mut self, _: &ClientInfo, _: Link) -> Result<Accept, String> {
            Ok(Accept { mode: MODE, width: 1280, height: 720, refresh: 60, colour: "bt709".into(), sdr_white: 0, peak: 0 })
        }
        fn keyframe(&mut self) {}
        fn input_clock(&self) -> Option<fn() -> i64> { Some(tick) }
        fn begin_input(&mut self, stamp: InputStamp) {
            assert!(self.pending.replace(stamp).is_none());
            assert!(stamp.recv > 0 && stamp.recv < stamp.queued && stamp.queued < stamp.dequeued);
        }
        fn input(&mut self, event: Event) {
            let block = matches!(event, Event::Text(_));
            self.events.send((self.pending, event, false)).unwrap();
            if block { self.resume.recv_timeout(TIMEOUT).unwrap(); }
        }
        fn click(&mut self, button: Button, _: bool) -> Option<ClickSample> {
            self.events.send((self.pending, Event::Button { button, down: true }, true)).unwrap();
            None
        }
        fn end_input(&mut self) { assert!(self.pending.take().is_some()); }
        fn pointer_moved(&mut self) { assert!(self.pending.is_none()); }
        fn left(&mut self) { assert!(self.pending.is_none()); }
    }

    let dir = tempfile::tempdir().unwrap();
    let (clock, ticks) = mpsc::channel();
    OBSERVE.set(clock).unwrap();
    let (events, rx) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let (host, client, _forwarder) = loopback(&dir, Measured { pending: None, events, resume: wait }, true);
    let ordered = client.host_features.iter().any(|f| f == "input_preview_v1");
    let clicks = client.host_features.iter().any(|f| f == "cursor_click_v1");
    let receive = || rx.recv_timeout(TIMEOUT).expect("missing input");

    // Text occupies a stream position but never receives a timing record.
    client.send(Event::Text("test".into()));
    assert!(matches!(receive(), (None, Event::Text(_), false)));
    ticks.try_iter().for_each(drop);
    // PointerTo alone has no early copy. Wait for the read and enqueue clocks
    // while the only consumer is still blocked inside the preceding call.
    client.send(Event::PointerTo { x: 0.1, y: 0.8 });
    let recv = ticks.recv_timeout(TIMEOUT).unwrap();
    let queued = ticks.recv_timeout(TIMEOUT).unwrap();
    let barrier = TICKS.fetch_add(1000, Ordering::SeqCst);
    resume.send(()).unwrap();
    let (stamp, actual, _) = receive();
    let s = stamp.unwrap();
    assert!(matches!(actual, Event::PointerTo { .. }));
    assert_eq!((s.kind, s.route, s.seq), ("abs", "stream", if ordered { 2 } else { 0 }));
    assert_eq!((s.recv, s.queued), (recv, queued));
    assert!(s.dequeued >= barrier + 1000);

    let events = [
        ("rel", Event::PointerBy { dx: 8., dy: 0. }),
        ("button_down", Event::Button { button: Button::Left, down: true }),
        ("rel", Event::PointerBy { dx: -8., dy: 0. }),
        ("button_up", Event::Button { button: Button::Left, down: false }),
        ("key_down", Event::Key { usage: 4, down: true }),
        ("key_down", Event::Key { usage: 4, down: true }),
        ("key_up", Event::Key { usage: 4, down: false }),
    ];
    if ordered {
        for (_, event) in &events { client.send(event.clone()); }
    }
    for (i, (kind, expected)) in events.into_iter().enumerate() {
        // On the legacy path relative motion travels independently of the stream.
        if !ordered { client.send(expected.clone()); }
        let (stamp, actual, click) = receive();
        let s = stamp.unwrap();
        assert_eq!(actual, expected);
        assert_eq!(click, clicks && kind == "button_down");
        assert_eq!((s.kind, s.seq), (kind, if ordered { 3 + i as u64 } else { 0 }));
        if ordered {
            assert!(matches!(s.route, "preview" | "stream"));
        } else {
            assert_eq!(s.route, if kind == "rel" { "datagram" } else { "stream" });
        }
        println!("{} {} {}", s.seq, s.route, s.kind);
    }
    client.send(Event::Scroll { dx: 0., dy: 1. });
    assert!(matches!(receive(), (None, Event::Scroll { .. }, false)));
    client.close();
    host.stop();
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
}

#[test]
#[ignore = "explicit loopback latency measurement"]
fn input_latency() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let (host, client, mut forwarder) = loopback(&dir, Sink(tx), false);
    let preview = client.host_features.iter().any(|feature| feature == "input_preview_v1");
    assert_eq!(preview, std::env::var("RM_INPUT_PREVIEW").as_deref() == Ok("1"));
    if std::env::var("RM_INPUT_AIM").as_deref() == Ok("1") {
        // The legacy protocol may merge or drop movements. Compare the target
        // at each button, never assume a one-to-one mapping for the moves.
        for round in 0..ROUNDS {
            if let Some(f) = &mut forwarder {
                f.before_send(round, "move");
            }
            for down in [true, false] {
                client.send(Event::PointerBy {
                    dx: if down { 8. } else { -8. },
                    dy: 0.,
                });
                thread::sleep(Duration::from_micros(500));
                client.send(Event::Button { button: Button::Left, down });
                thread::sleep(Duration::from_micros(500));
            }
        }
        let mut position = 0.;
        let mut wrong_down = 0;
        let mut wrong_up = 0;
        let mut edges = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        while edges < ROUNDS * 2 {
            let (_, event) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            match event {
                Event::PointerBy { dx, .. } => position += dx,
                Event::Button { button: Button::Left, down } => {
                    assert_eq!(down, edges % 2 == 0);
                    edges += 1;
                    if down && position != 8. {
                        wrong_down += 1;
                    }
                    if !down && position != 0. {
                        wrong_up += 1;
                    }
                }
                _ => panic!("unexpected event {event:?}"),
            }
        }
        client.close();
        host.stop();
        println!("input_preview_v1={preview} reversals={ROUNDS} wrong_down={wrong_down} wrong_up={wrong_up}");
        if preview {
            assert_eq!((wrong_down, wrong_up), (0, 0));
            assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        }
        return;
    }
    println!("input_preview_v1={preview}, events={}", ROUNDS * sequence(0).len());
    let mut sent = Vec::with_capacity(ROUNDS * sequence(0).len());
    for round in 0..ROUNDS {
        for (group, event) in sequence(round) {
            let pace = !matches!(event, Event::PointerTo { .. });
            let expected = event.clone();
            if let Some(f) = &mut forwarder {
                f.before_send(round, group);
            }
            let start = Instant::now();
            client.send(event);
            sent.push((group, expected, start));
            // Keep each absolute move and its button edge back to back.
            if pace {
                std::thread::sleep(Duration::from_micros(500));
            }
        }
    }

    let mut samples = BTreeMap::<_, Vec<Duration>>::new();
    let timeout = Duration::from_secs(10);
    let deadline = forwarder.as_ref().map(|_| Instant::now() + timeout);
    for (i, (group, expected, start)) in sent.iter().enumerate() {
        let (end, actual) = rx
            .recv_timeout(deadline.map_or(timeout, |end| end.saturating_duration_since(Instant::now())))
            .unwrap_or_else(|err| panic!("event {i}/{} ({group}) missing: {expected:?}, {err}", sent.len()));
        assert_eq!(&actual, expected, "event {i}/{} ({group}) out of sequence", sent.len());
        let latency = end.checked_duration_since(*start).expect("input before send");
        samples.entry(*group).or_default().push(latency);
        if matches!(expected, Event::Key { .. } | Event::Button { .. }) {
            samples.entry("keys+buttons").or_default().push(latency);
        }
    }
    client.close();
    host.stop();
    drop(forwarder);
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected), "unexpected trailing input");

    for (group, mut times) in samples {
        times.sort_unstable();
        let n = times.len();
        let us = |p: usize| times[(n * p).div_ceil(100) - 1].as_secs_f64() * 1e6;
        println!("{group:20} n={n} p50={:.1} µs p95={:.1} µs p99={:.1} µs", us(50), us(95), us(99));
    }
}
