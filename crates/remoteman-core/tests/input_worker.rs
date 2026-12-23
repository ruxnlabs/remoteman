//! Real QUIC on loopback. No desktop, no injection.
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicI64, Ordering},
    mpsc,
};
use std::thread::{self, ThreadId};
use std::time::Duration;

use remoteman_core::host::{
    Accept, ClickSample, ClientInfo, Host, HostHandler, HostOptions, InputBackend, InputStamp, Link, Permissions,
    SecondDevice,
};
use remoteman_core::{Button, Chroma, Client, Codec, Display, Event, Frame, Handler, InputMode, Message, Mode, Options, StreamInfo};

fn test_input_mode() -> InputMode {
    if std::env::var("RM_CURSOR_PREDICT").as_deref() == Ok("0") {
        if std::env::var("RM_INPUT_PREVIEW").as_deref() == Ok("1") { InputMode::Ordered } else { InputMode::Legacy }
    } else {
        InputMode::Clicks
    }
}

const WAIT: Duration = Duration::from_secs(5);
const MAINTENANCE: Duration = Duration::from_millis(10);
const MODE: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };
const KEY: Event = Event::Key { usage: 4, down: true };
type Permission = Arc<dyn Fn() -> bool + Send + Sync>;

static TICKS: AtomicI64 = AtomicI64::new(1);
static CLOCK: OnceLock<mpsc::Sender<i64>> = OnceLock::new();
static PAUSE_READ: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
fn tick() -> i64 {
    let pause = PAUSE_READ.lock().unwrap().take();
    let n = TICKS.fetch_add(1, Ordering::SeqCst);
    let _ = CLOCK.get().unwrap().send(n);
    if let Some(resume) = pause {
        resume.recv_timeout(WAIT).unwrap();
    }
    n
}

#[derive(Debug)]
enum Seen {
    Connected(ThreadId),
    Blocked(&'static str, mpsc::Sender<()>),
    Returned(&'static str),
    Input(ThreadId, Event, Option<InputStamp>),
    Released(ThreadId, Event),
    Revoked(ThreadId),
    Wake(Option<u64>),
    BackendDropped,
    Left,
    HandlerDropped,
}

fn block(tx: &mpsc::Sender<Seen>, name: &'static str) {
    let (release, wait) = mpsc::channel();
    tx.send(Seen::Blocked(name, release)).unwrap();
    wait.recv_timeout(WAIT).unwrap();
    tx.send(Seen::Returned(name)).unwrap();
}

struct Desk {
    tx: mpsc::Sender<Seen>,
    link: Option<Link>,
    timed: bool,
    supervised: bool,
    permissions: mpsc::Sender<Permission>,
    maintenance: Option<mpsc::Sender<(ThreadId, bool)>>,
    fenced: mpsc::Sender<(ThreadId, bool, bool)>,
}

impl HostHandler for Desk {
    fn supervised_input(&self) -> bool { self.supervised }
    fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
        self.link = Some(link);
        self.tx.send(Seen::Connected(thread::current().id())).unwrap();
        Ok(Accept { mode: MODE, width: 640, height: 480, refresh: 60, colour: "bt709".into(), sdr_white: 0, peak: 0 })
    }
    fn input_backend(&mut self) -> Option<Box<dyn InputBackend>> {
        Some(Box::new(Backend {
            tx: self.tx.clone(),
            permissions: self.permissions.clone(),
            block_key_up: self.supervised && self.timed,
            link: self.link.take().unwrap(),
            stamp: None,
            maintenance: self.maintenance.clone(),
            fenced: self.fenced.clone(),
        }))
    }
    fn input_clock(&self) -> Option<fn() -> i64> {
        self.timed.then_some(tick)
    }
    fn input(&mut self, _: Event) {
        panic!("input entered the shared FIFO")
    }
    fn keyframe(&mut self) {}
    fn message(&mut self, message: &Message) {
        match message {
            Message::Clipboard { .. } => block(&self.tx, "clipboard"),
            Message::Configure { .. } => block(&self.tx, "configure"),
            Message::Display { .. } => block(&self.tx, "display"),
            _ => {}
        }
    }
    fn left(&mut self) {
        let _ = self.tx.send(Seen::Left);
    }
}
impl Drop for Desk {
    fn drop(&mut self) {
        let _ = self.tx.send(Seen::HandlerDropped);
    }
}

struct Backend {
    tx: mpsc::Sender<Seen>,
    permissions: mpsc::Sender<Permission>,
    block_key_up: bool,
    link: Link,
    stamp: Option<InputStamp>,
    maintenance: Option<mpsc::Sender<(ThreadId, bool)>>,
    fenced: mpsc::Sender<(ThreadId, bool, bool)>,
}
impl InputBackend for Backend {
    fn bind_permission(&mut self, live: Permission) {
        self.permissions.send(live).unwrap();
    }
    fn maintenance_interval(&self) -> Option<Duration> {
        self.maintenance.as_ref().map(|_| MAINTENANCE)
    }
    fn maintain_input(&mut self, live: bool) {
        assert!(self.stamp.is_none());
        let _ = self.maintenance.as_ref().unwrap().send((thread::current().id(), live));
    }
    fn maintain_fenced(&mut self, authorized: bool, held: bool) {
        assert!(self.stamp.is_none());
        let _ = self.fenced.send((thread::current().id(), authorized, held));
    }
    fn finish_input(&mut self) {
        assert!(self.stamp.is_none());
        if let Some(tx) = &self.maintenance {
            let _ = tx.send((thread::current().id(), false));
        }
    }
    fn revoke_input(&mut self) {
        self.tx.send(Seen::Revoked(thread::current().id())).unwrap();
    }
    fn release_input(&mut self, up: Event) {
        assert!(self.stamp.is_none());
        self.tx.send(Seen::Released(thread::current().id(), up)).unwrap();
    }
    fn begin_input(&mut self, stamp: InputStamp) {
        assert!(self.stamp.replace(stamp).is_none());
        assert!(stamp.recv < stamp.queued && stamp.queued < stamp.dequeued);
        if self.block_key_up && stamp.kind == "key_up" {
            block(&self.tx, "begin");
        }
    }
    fn end_input(&mut self) {
        assert!(self.stamp.take().is_some());
    }
    fn input(&mut self, event: Event) {
        match &event {
            Event::Text(s) if s == "hold" => return block(&self.tx, "input"),
            Event::Text(s) if s == "fail" => panic!("test backend failure"),
            Event::PointerBy { .. } | Event::PointerTo { .. } | Event::ButtonAt { .. } => {
                assert_eq!(self.link.cursor_motion(), None)
            }
            _ => {}
        }
        let _ = self.tx.send(Seen::Input(thread::current().id(), event, self.stamp));
    }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> {
        self.input(Event::Button { button, down: true });
        Some(ClickSample { before: probe.then_some([0.25, 0.5]), after: [0.5, 0.5] })
    }
    fn pointer_moved(&mut self) {
        assert!(self.stamp.is_none());
        let _ = self.tx.send(Seen::Wake(self.link.cursor_motion()));
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.tx.send(Seen::BackendDropped);
    }
}

struct View {
    ready: mpsc::Sender<()>,
    closed: mpsc::Sender<String>,
    clicks: mpsc::Sender<Message>,
}
impl Handler for View {
    fn stream(&mut self, _: &StreamInfo) {
        let _ = self.ready.send(());
    }
    fn frame(&mut self, _: &Frame, _: Option<i64>) {}
    fn closed(&mut self, reason: &str) {
        let _ = self.closed.send(reason.into());
    }
    fn message(&mut self, message: &Message) {
        if matches!(message, Message::CursorClick { .. }) {
            let _ = self.clicks.send(message.clone());
        }
    }
}

struct Rig {
    host: Host,
    dir: tempfile::TempDir,
    rx: mpsc::Receiver<Seen>,
    permissions: mpsc::Receiver<Permission>,
    fenced: mpsc::Receiver<(ThreadId, bool, bool)>,
}
struct Device {
    client: Client,
    closed: mpsc::Receiver<String>,
    clicks: mpsc::Receiver<Message>,
}

impl Rig {
    fn start(timed: bool) -> Self {
        Self::start_with(timed, None)
    }
    fn start_with(timed: bool, maintenance: Option<mpsc::Sender<(ThreadId, bool)>>) -> Self {
        Self::start_policy(timed, maintenance, false)
    }
    fn start_policy(timed: bool, maintenance: Option<mpsc::Sender<(ThreadId, bool)>>, supervised: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let (bind, permissions) = mpsc::channel();
        let (pulse, fenced) = mpsc::channel();
        let host = Host::start(
            HostOptions {
                input_mode: test_input_mode(),
                listen: "127.0.0.1:0".parse().unwrap(),
                state: dir.path().join("host"),
                name: "host".into(),
                os: "windows".into(),
                features: vec!["video".into(), "input".into(), "cursor".into(), "input_button_at_v1".into()],
                pair: true,
                test_drop_one_in: None,
                wan_relay: None,
            },
            Desk { tx, link: None, timed, supervised, maintenance, permissions: bind, fenced: pulse },
        )
        .unwrap();
        Self { host, dir, rx, permissions, fenced }
    }
    fn connect(&self, name: &str) -> Device {
        Self::connect_to(&self.host, &self.dir, name)
    }
    fn connect_to(host: &Host, dir: &tempfile::TempDir, name: &str) -> Device {
        host.set_pairing(true);
        let (start, ready) = mpsc::channel();
        let (end, closed) = mpsc::channel();
        let (report, clicks) = mpsc::channel();
        let client = Client::connect(
            Options {
                input_mode: test_input_mode(),
                host: host.address.to_string(),
                state: dir.path().join(name),
                pair: true,
                name: name.into(),
                display: Display {
                    width: 640,
                    height: 480,
                    scale: 1.,
                    refresh: 60,
                    placement: Default::default(),
                    hdr: false,
                    headroom: 0.,
                },
                decoders: vec![MODE],
                test_drop_one_in: None,
                test_delay_lost_ms: None,
                cursor: true,
                unlock: None,
                attach_only: false,
                wan_relay: None, expect_fingerprint: None,
            },
            View { ready: start, closed: end, clicks: report },
        )
        .unwrap();
        ready.recv_timeout(WAIT).unwrap();
        Device { client, closed, clicks }
    }
    fn next(&self) -> Seen {
        self.rx.recv_timeout(WAIT).unwrap()
    }
    fn blocked(&self, name: &str) -> mpsc::Sender<()> {
        let seen = self.next();
        let Seen::Blocked(what, release) = seen else { panic!("expected {name}, saw {seen:?}") };
        assert_eq!(what, name);
        release
    }
    fn quiet(&self) {
        assert!(matches!(self.rx.recv_timeout(Duration::from_millis(50)), Err(mpsc::RecvTimeoutError::Timeout)));
    }
}

// Set negotiation and the host switch before starting any QUIC threads.
// Each child has its own clock and cannot change another test's environment.
#[test]
fn blocked_worker_absolute_burst() {
    let Ok(case) = std::env::var("RM_TEST_WORKER_BURST") else {
        for case in ["off", "default", "legacy"] {
            let mut run = std::process::Command::new(std::env::current_exe().unwrap());
            run.args(["--exact", "blocked_worker_absolute_burst", "--nocapture"])
                .env("RM_TEST_WORKER_BURST", case)
                .env("RM_CURSOR_PREDICT", if case == "legacy" { "0" } else { "1" })
                .env("RM_INPUT_PREVIEW", "0")
                .env_remove("RM_INPUT_COALESCE");
            if case == "off" {
                run.env("RM_INPUT_COALESCE", "0");
            }
            assert!(run.status().unwrap().success(), "{case}");
        }
        return;
    };
    let (tx, ticks) = mpsc::channel();
    CLOCK.set(tx).unwrap();
    let rig = Rig::start(true);
    let d = rig.connect("desktop");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let tracked = case != "legacy";
    assert_eq!(d.client.host_features.iter().any(|f| f == "cursor_absolute_v1"), tracked);
    let hold = || {
        d.client.send(Event::Text("hold".into()));
        let release = rig.blocked("input");
        ticks.try_iter().for_each(drop);
        release
    };
    let tick = || ticks.recv_timeout(WAIT).unwrap();
    let position = |n: u64| Event::PointerTo { x: n as f32 / 64., y: 0.5 };
    let expect = |event: Event, seq: u64| {
        let Seen::Input(_, actual, Some(stamp)) = rig.next() else { panic!("missing {event:?}") };
        assert_eq!(actual, event);
        assert_eq!(stamp.seq, if tracked { seq } else { 0 });
        if matches!(event, Event::PointerTo { .. } | Event::PointerBy { .. } | Event::ButtonAt { .. }) {
            assert!(matches!(rig.next(), Seen::Wake(id) if id == tracked.then_some(seq)));
        }
        stamp
    };

    // 1 kHz × 20 ms of backlog. Use the reliable copy alone so each send
    // produces one read and one queued stamp. The next read proves the
    // previous enqueue completed. No sleeps or scheduling assumptions.
    let release = hold();
    let mut stamps = Vec::new();
    for n in 1..=20 {
        d.client.send(position(n));
        stamps.push((tick(), tick()));
    }
    d.client.send(Event::Text("end".into()));
    tick();
    release.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("input")));
    let mut replayed = 0;
    for n in (if case == "default" { 20 } else { 1 })..=20 {
        let stamp = expect(position(n), n + 1);
        assert_eq!((stamp.recv, stamp.queued), stamps[n as usize - 1]);
        replayed += 1;
    }
    assert!(matches!(rig.next(), Seen::Input(_, Event::Text(s), None) if s == "end"));
    println!("worker burst case={case} queued=20 replayed={replayed}");
    if case != "default" {
        return;
    }

    // Pause on the second read, after the first enqueue and before the
    // second. Both positions have consecutive IDs across these barriers.
    let mut seq = 22;
    for barrier in ["configure", "display", "permissions"] {
        let release = hold();
        seq += 1;
        d.client.send(position(1));
        tick();
        tick();
        let (resume, wait) = mpsc::channel();
        *PAUSE_READ.lock().unwrap() = Some(wait);
        d.client.send(position(2));
        tick();
        match barrier {
            "configure" => rig.host.tell_handler(Message::Configure {
                display: None, bitrate: None, decoders: None, adapt: None, gaming: None,
            }),
            "display" => rig.host.tell_handler(Message::Display {
                index: 1, on: false, display: None, side: Default::default(), message: String::new(),
            }),
            _ => {
                let fp = rig.host.devices().into_iter().find(|d| d.connected).unwrap().fingerprint;
                rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
                rig.host.set_permissions(&fp, Permissions::default()).unwrap();
            }
        }
        resume.send(()).unwrap();
        tick();
        d.client.send(Event::Text("end".into()));
        tick();
        release.send(()).unwrap();
        assert!(matches!(rig.next(), Seen::Returned("input")));
        expect(position(1), seq + 1);
        if barrier != "permissions" {
            rig.blocked(barrier).send(()).unwrap();
            assert!(matches!(rig.next(), Seen::Returned(name) if name == barrier));
        }
        expect(position(2), seq + 2);
        assert!(matches!(rig.next(), Seen::Input(_, Event::Text(s), None) if s == "end"));
        seq += 3;
    }

    // A joined device uses an unnumbered stream, but its button affects
    // the same desktop. Revoke it with its release still in the queue.
    rig.host.set_second_device(SecondDevice::Control);
    let controller = rig.connect("controller");
    controller.client.send(Event::Button { button: Button::Back, down: true });
    assert!(matches!(rig.next(), Seen::Input(_, Event::Button { button: Button::Back, down: true }, _)));
    let release = hold();
    seq += 1;
    controller.client.send(Event::Button { button: Button::Back, down: false });
    tick();
    tick();
    let fp = rig.host.devices().into_iter().find(|d| d.joined).unwrap().fingerprint;
    rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
    for n in 1..=3 {
        d.client.send(position(n));
        tick();
        tick();
    }
    d.client.send(Event::Text("end".into()));
    tick();
    release.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("input")));
    assert!(matches!(rig.next(), Seen::Released(_, Event::Button { button: Button::Back, down: false })));
    for n in 1..=3 {
        expect(position(n), seq + n);
    }
    assert!(matches!(rig.next(), Seen::Input(_, Event::Text(s), None) if s == "end"));
    seq += 4;
    let up = Event::Button { button: Button::Back, down: false };
    d.client.send(up.clone());
    seq += 1;
    expect(up, seq);

    // Block before the first down. Queued and delivered downs, overlapping
    // buttons, the shared ButtonAt ID and every relative delta must survive.
    assert!(d.client.host_features.iter().any(|f| f == "input_button_at_v1"));
    let release = hold();
    seq += 1;
    let edge = |down| Event::ButtonAt { x: 0.25, y: 0.5, button: Button::Forward, down };
    let left = |down| Event::Button { button: Button::Left, down };
    let delta = Event::PointerBy { dx: 1., dy: -2. };
    let events = [
        edge(true),
        position(1),
        position(2),
        left(true),
        edge(false),
        position(3),
        position(4),
        left(false),
        position(5),
        KEY,
        position(6),
        Event::Scroll { dx: 0., dy: 1. },
        position(7),
        Event::Display(1),
        position(8),
        delta.clone(),
        delta,
        position(9),
    ];
    for event in &events {
        d.client.send(event.clone());
    }
    // At least one queued tick per timed event, regardless of which copy
    // won. Keep the worker blocked through the initial drag.
    for _ in events.iter().filter(|e| !matches!(e, Event::Display(_))) {
        tick();
    }
    release.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("input")));
    let mut i = 0;
    while i < events.len() {
        let event = events[i].clone();
        // Consecutive queued PointerBy deltas coalesce into one summed move with the latest ID.
        if let Event::PointerBy { dx: mut sdx, dy: mut sdy } = event {
            seq += 1;
            while i + 1 < events.len()
                && let Event::PointerBy { dx, dy } = events[i + 1]
            {
                sdx += dx;
                sdy += dy;
                seq += 1;
                i += 1;
            }
            expect(Event::PointerBy { dx: sdx, dy: sdy }, seq);
            i += 1;
            continue;
        }
        seq += 1;
        if matches!(event, Event::Display(_) | Event::Scroll { .. }) {
            assert!(matches!(rig.next(), Seen::Input(_, actual, None) if actual == event));
        } else {
            expect(event, seq);
        }
        i += 1;
    }
    // A view-only transition during a combined drag releases the held
    // modifier and button on the same worker, with no second move.
    d.client.send(edge(true));
    expect(edge(true), seq + 1);
    let fp = rig.host.devices().into_iter().find(|d| d.connected && !d.joined).unwrap().fingerprint;
    rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
    let Seen::Released(worker, Event::Key { usage: 4, down: false }) = rig.next() else { panic!("key held") };
    assert!(matches!(rig.next(), Seen::Released(id, Event::Button { button: Button::Forward, down: false }) if id == worker));
}

#[test]
fn independent_worker_orders_feedback_stamps_and_both_display_fences() {
    let (tx, ticks) = mpsc::channel();
    CLOCK.set(tx).unwrap();
    let rig = Rig::start(true);
    let d = rig.connect("first");
    let Seen::Connected(host) = rig.next() else { panic!() };
    rig.host.tell_handler(Message::Clipboard { on: false });
    let unblock = rig.blocked("clipboard");
    d.client.send(KEY);
    let Seen::Input(worker, KEY, Some(_)) = rig.next() else { panic!() };
    assert_ne!(worker, host);

    let motion = d.client.pointer_by_tracked(1., 0.);
    assert!(matches!(rig.next(), Seen::Input(id, Event::PointerBy { .. }, Some(_)) if id == worker));
    let tracked = d.client.host_features.iter().any(|f| f == "cursor_motion_v1");
    assert!(matches!(rig.next(), Seen::Wake(id) if id == tracked.then_some(motion)));
    let click = d.client.button_tracked(Button::Left);
    assert!(matches!(rig.next(), Seen::Input(id, Event::Button { down: true, .. }, Some(_)) if id == worker));
    if click != 0 {
        let probe = std::env::var("RM_CURSOR_PROBE").as_deref() == Ok("1");
        assert!(matches!(d.clicks.recv_timeout(WAIT).unwrap(), Message::CursorClick {
            click: c, motion: m, before, ..
        } if (c, m, before) == (click, motion, probe.then_some([0.25, 0.5]))));
    }
    unblock.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("clipboard")));

    for (name, m) in [
        ("configure", Message::Configure { display: None, bitrate: Some(1_000_000), decoders: None, adapt: None, gaming: None }),
        (
            "display",
            Message::Display { index: 1, on: false, display: None, side: Default::default(), message: String::new() },
        ),
    ] {
        d.client.send(Event::Text("hold".into()));
        let release = rig.blocked("input");
        rig.host.tell_handler(m);
        rig.quiet();
        release.send(()).unwrap();
        assert!(matches!(rig.next(), Seen::Returned("input")));
        let resume = rig.blocked(name);
        ticks.try_iter().for_each(drop);
        d.client.send(Event::PointerTo { x: 0.5, y: 0.5 });
        let recv = ticks.recv_timeout(WAIT).unwrap();
        let queued = ticks.recv_timeout(WAIT).unwrap();
        rig.quiet();
        let barrier = TICKS.fetch_add(1000, Ordering::SeqCst);
        resume.send(()).unwrap();
        assert!(matches!(rig.next(), Seen::Returned(n) if n == name));
        let Seen::Input(id, Event::PointerTo { .. }, Some(s)) = rig.next() else { panic!() };
        assert_eq!((id, s.recv, s.queued), (worker, recv, queued));
        assert!(s.dequeued >= barrier + 1000);
        assert!(matches!(rig.next(), Seen::Wake(_)));
    }
    // A view-only transition must also exclude work already in the FIFO.
    d.client.send(Event::Text("hold".into()));
    let release = rig.blocked("input");
    ticks.try_iter().for_each(drop);
    d.client.send(Event::PointerTo { x: 0.1, y: 0.1 });
    ticks.recv_timeout(WAIT).unwrap();
    ticks.recv_timeout(WAIT).unwrap();
    let fp = rig.host.devices().into_iter().find(|d| d.connected).unwrap().fingerprint;
    rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
    release.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("input")));
    assert!(matches!(rig.next(), Seen::Released(id, Event::Key { usage: 4, down: false }) if id == worker));
    assert!(matches!(rig.next(), Seen::Released(id, Event::Button { button: Button::Left, down: false }) if id == worker));
    rig.host.tell_handler(Message::Configure { display: None, bitrate: None, decoders: None, adapt: None, gaming: None });
    rig.blocked("configure").send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("configure")));
    d.client.close();
    assert!(matches!(rig.next(), Seen::BackendDropped));
    assert!(matches!(rig.next(), Seen::Left));
    rig.host.stop();
    assert!(matches!(rig.rx.recv_timeout(WAIT), Ok(Seen::HandlerDropped)));
}

#[test]
fn maintenance_observes_deadlines_fences_and_revocation_on_the_worker() {
    let (tx, pulses) = mpsc::channel();
    let rig = Rig::start_with(false, Some(tx));
    let d = rig.connect("lead");
    let Seen::Connected(host) = rig.next() else { panic!() };
    let tick = || pulses.recv_timeout(WAIT).unwrap();
    let (worker, live) = tick();
    assert!(!live);
    assert_ne!(worker, host);
    d.client.send(KEY);
    assert!(matches!(rig.next(), Seen::Input(id, KEY, _) if id == worker));
    pulses.try_iter().for_each(drop);
    assert_eq!(tick(), (worker, true));
    d.client.send(Event::Key { usage: 4, down: false });
    assert!(matches!(rig.next(), Seen::Input(id, Event::Key { usage: 4, down: false }, _) if id == worker));
    pulses.try_iter().for_each(drop);
    assert_eq!(tick(), (worker, false));

    // Keep work queued across a deadline. Maintenance must run between
    // these two calls, never in parallel with either one.
    d.client.send(KEY);
    assert!(matches!(rig.next(), Seen::Input(id, KEY, _) if id == worker));
    d.client.send(Event::Text("hold".into()));
    let release = rig.blocked("input");
    rig.host.tell_handler(Message::Configure { display: None, bitrate: None, decoders: None, adapt: None, gaming: None });
    pulses.try_iter().for_each(drop);
    let quiet = || assert_eq!(pulses.recv_timeout(MAINTENANCE * 3), Err(mpsc::RecvTimeoutError::Timeout));
    quiet();
    release.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("input")));
    let resume = rig.blocked("configure");
    assert_eq!(pulses.try_recv(), Ok((worker, true)));
    let fp = rig.host.devices().into_iter().find(|d| d.connected).unwrap().fingerprint;
    rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
    quiet();
    assert!(matches!(rig.fenced.try_recv(), Err(mpsc::TryRecvError::Empty)));
    resume.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("configure")));
    assert!(matches!(rig.next(), Seen::Released(id, Event::Key { usage: 4, down: false }) if id == worker));
    assert_eq!(tick(), (worker, false));
    assert_eq!(tick(), (worker, false));
}

#[test]
fn maintenance_releases_departed_holders_and_starts_empty_on_reconnect() {
    let (tx, pulses) = mpsc::channel();
    let rig = Rig::start_with(false, Some(tx));
    rig.host.set_second_device(SecondDevice::Control);
    let lead = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let joined = rig.connect("controller");
    let shift = |down| Event::Key { usage: 0xe1, down };
    let left = |down| Event::Button { button: Button::Left, down };
    let tick = || pulses.recv_timeout(WAIT).unwrap();
    joined.client.send(left(true));
    let Seen::Input(worker, event, _) = rig.next() else { panic!() };
    assert_eq!(event, left(true));
    pulses.try_iter().for_each(drop);
    assert_eq!(tick(), (worker, true));
    lead.client.send(shift(true));
    assert!(matches!(rig.next(), Seen::Input(id, event, _) if id == worker && event == shift(true)));
    joined.client.close();
    assert!(matches!(rig.next(), Seen::Released(id, event) if id == worker && event == left(false)));
    pulses.try_iter().for_each(drop);
    assert_eq!(tick(), (worker, true));

    lead.client.send(left(true));
    assert!(matches!(rig.next(), Seen::Input(id, event, _) if id == worker && event == left(true)));
    pulses.try_iter().for_each(drop);
    assert!(rig.host.drop_client());
    assert!(matches!(rig.next(), Seen::Released(id, event) if id == worker && event == shift(false)));
    assert!(matches!(rig.next(), Seen::Released(id, event) if id == worker && event == left(false)));
    assert!(matches!(rig.next(), Seen::BackendDropped));
    assert!(matches!(rig.next(), Seen::Left));
    assert_eq!(pulses.try_iter().last(), Some((worker, false)));

    let _again = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let (replacement, live) = tick();
    assert_ne!(replacement, worker);
    assert!(!live);
}

#[test]
fn supervised_fence_tracks_holds_and_permanent_revocation() {
    let (tx, pulses) = mpsc::channel();
    let rig = Rig::start_policy(false, Some(tx), true);
    let lead = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let fp = rig.host.devices().into_iter().find(|d| d.connected).unwrap().fingerprint;
    lead.client.send(KEY);
    let Seen::Input(worker, KEY, _) = rig.next() else { panic!() };
    rig.host.tell_handler(Message::Configure { display: None, bitrate: None, decoders: None, adapt: None, gaming: None });
    let resume = rig.blocked("configure");
    pulses.try_iter().for_each(drop);
    let tick = || rig.fenced.recv_timeout(WAIT).unwrap();
    assert_eq!(tick(), (worker, true, true));

    rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
    rig.host.set_permissions(&fp, Permissions::default()).unwrap();
    rig.fenced.try_iter().for_each(drop);
    tick(); // A callback may already have sampled the grant before revocation.
    assert_eq!(tick(), (worker, false, true));
    assert!(matches!(pulses.try_recv(), Err(mpsc::TryRecvError::Empty)));
    resume.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("configure")));
}

#[test]
fn supervised_idle_grant_is_revoked_even_if_permission_immediately_returns() {
    let (tx, pulses) = mpsc::channel();
    let rig = Rig::start_policy(false, Some(tx), true);
    let _lead = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let (worker, held) = pulses.recv_timeout(WAIT).unwrap();
    assert!(!held);
    let fp = rig.host.devices().into_iter().find(|d| d.connected).unwrap().fingerprint;
    let live = rig.permissions.recv_timeout(WAIT).unwrap();
    assert!(live());
    rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
    rig.host.set_permissions(&fp, Permissions::default()).unwrap();
    assert!(!live());
    assert!(matches!(rig.next(), Seen::Revoked(id) if id == worker));
    pulses.try_iter().for_each(drop);
    assert!(matches!(pulses.recv_timeout(4 * MAINTENANCE), Err(mpsc::RecvTimeoutError::Timeout)));
}

#[test]
fn supervised_blocked_worker_discards_backlog_even_if_saving_revocation_fails() {
    // Keep the diagnostic clock private and use just the reliable stream.
    if std::env::var_os("RM_TEST_SUPERVISED_WORKER").is_none() {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "supervised_blocked_worker_discards_backlog_even_if_saving_revocation_fails"])
            .env("RM_TEST_SUPERVISED_WORKER", "1")
            .env("RM_CURSOR_PREDICT", "0")
            .env("RM_INPUT_PREVIEW", "0")
            .status().unwrap();
        assert!(run.success());
        return;
    }
    let (tx, ticks) = mpsc::channel();
    CLOCK.set(tx).unwrap();
    let rig = Rig::start_policy(true, None, true);
    let lead = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let live = rig.permissions.recv_timeout(WAIT).unwrap();
    let fp = rig.host.devices().into_iter().find(|d| d.connected).unwrap().fingerprint;
    lead.client.send(KEY);
    let Seen::Input(worker, KEY, _) = rig.next() else { panic!() };
    lead.client.send(Event::Text("hold".into()));
    let release = rig.blocked("input");
    assert!(live());

    // Each next read proves the preceding record entered the blocked FIFO.
    ticks.try_iter().for_each(drop);
    let tick = || ticks.recv_timeout(WAIT).unwrap();
    lead.client.send(Event::Text("queued".into()));
    tick();
    lead.client.send(Event::Key { usage: 4, down: false });
    tick();
    tick();
    lead.client.send(Event::Text("tail".into()));
    tick();

    let tmp = rig.dir.path().join("host/host/permissions.json.tmp");
    std::fs::create_dir(&tmp).unwrap();
    assert!(rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).is_err());
    assert!(!rig.host.permissions(&fp).input);
    assert!(!live());
    std::fs::remove_dir(tmp).unwrap();
    rig.host.set_permissions(&fp, Permissions::default()).unwrap();
    assert!(rig.host.permissions(&fp).input);
    assert!(!live());
    lead.client.send(Event::Text("after re-grant".into()));
    tick();
    lead.client.send(Event::Text("last".into()));
    tick();
    rig.host.tell_handler(Message::Configure { display: None, bitrate: None, decoders: None, adapt: None, gaming: None });
    release.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("input")));
    assert!(matches!(rig.next(), Seen::Revoked(id) if id == worker));
    assert!(matches!(rig.next(), Seen::Released(id, Event::Key { usage: 4, down: false }) if id == worker));
    rig.blocked("configure").send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("configure")));
    lead.client.close();
    assert!(matches!(rig.next(), Seen::BackendDropped));
    assert!(matches!(rig.next(), Seen::Left));

    let next = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let replacement = rig.permissions.recv_timeout(WAIT).unwrap();
    assert!(replacement() && !live());
    next.client.send(KEY);
    assert!(matches!(rig.next(), Seen::Input(id, KEY, _) if id != worker));
    // Disconnect between begin_input and input. Only the host's release
    // should run, even on a worker without periodic maintenance.
    next.client.send(Event::Key { usage: 4, down: false });
    let resume = rig.blocked("begin");
    assert!(rig.host.drop_client());
    assert!(!replacement());
    resume.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("begin")));
    assert!(matches!(rig.next(), Seen::Released(_, Event::Key { usage: 4, down: false })));
    assert!(matches!(rig.next(), Seen::BackendDropped));
}

#[test]
fn joined_controller_departure_releases_only_its_holds_without_periodic_maintenance() {
    let rig = Rig::start(false);
    rig.host.set_second_device(SecondDevice::Control);
    let lead = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let joined = rig.connect("controller");
    lead.client.send(KEY);
    let Seen::Input(worker, KEY, _) = rig.next() else { panic!() };
    joined.client.send(Event::Button {button: Button::Left, down: true});
    assert!(matches!(rig.next(), Seen::Input(id, Event::Button {button: Button::Left, down: true}, _) if id == worker));
    joined.client.close();
    assert!(matches!(rig.next(), Seen::Released(id, Event::Button {button: Button::Left, down: false}) if id == worker));
    lead.client.send(Event::Key {usage: 4, down: false});
    assert!(matches!(rig.next(), Seen::Input(id, Event::Key {usage: 4, down: false}, _) if id == worker));
}

#[test]
fn supervised_trial_keeps_joined_devices_view_only_and_never_promises_a_click_sample() {
    let rig = Rig::start_policy(false, None, true);
    rig.host.set_second_device(SecondDevice::Control);
    let lead = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let joined = rig.connect("controller");
    assert!(lead.client.host_features.iter().any(|f| f == "input"));
    assert!(!lead.client.host_features.iter().any(|f| f == "cursor_click_v1"));
    assert!(!joined.client.host_features.iter().any(|f| f == "input"));
    joined.client.send(KEY);
    assert!(matches!(rig.rx.recv_timeout(Duration::from_millis(60)), Err(mpsc::RecvTimeoutError::Timeout)));
    let live = rig.permissions.recv_timeout(WAIT).unwrap();
    let fp = rig.host.devices().into_iter().find(|d| d.joined).unwrap().fingerprint;
    rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
    assert!(live());
    lead.client.send(Event::Key { usage: 0xe1, down: true });
    assert!(matches!(rig.next(), Seen::Input(_, Event::Key { usage: 0xe1, down: true }, _)));
}

#[test]
fn control_shares_the_fifo_and_takeover_joins_the_old_worker() {
    let rig = Rig::start(false);
    rig.host.set_second_device(SecondDevice::Control);
    let first = rig.connect("lead");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    let second = rig.connect("controller");
    second.client.send(KEY);
    let Seen::Input(worker, KEY, _) = rig.next() else { panic!() };
    first.client.send(Event::Display(1));
    assert!(matches!(rig.next(), Seen::Input(id, Event::Display(1), _) if id == worker));
    let fp = rig.host.devices().into_iter().find(|d| d.joined).unwrap().fingerprint;
    rig.host.set_permissions(&fp, Permissions { input: false, ..Default::default() }).unwrap();
    assert!(matches!(rig.next(), Seen::Released(id, Event::Key { usage: 4, down: false }) if id == worker));
    second.client.send(KEY);
    rig.quiet();
    first.client.send(Event::Text("hold".into()));
    let release = rig.blocked("input");
    rig.quiet();
    first.client.send(KEY);
    rig.host.set_second_device(SecondDevice::TakeOver);
    thread::scope(|scope| {
        let next = scope.spawn(|| Rig::connect_to(&rig.host, &rig.dir, "replacement"));
        first.closed.recv_timeout(WAIT).unwrap();
        rig.quiet();
        release.send(()).unwrap();
        assert!(matches!(rig.next(), Seen::Returned("input")));
        assert!(matches!(rig.next(), Seen::BackendDropped));
        assert!(matches!(rig.next(), Seen::Left));
        assert!(matches!(rig.next(), Seen::Connected(_)));
        let replacement = next.join().unwrap();
        replacement.client.send(Event::Display(1));
        assert!(matches!(rig.next(), Seen::Input(id, Event::Display(1), _) if id != worker));
    });
}

#[test]
fn overflow_and_panic_close_only_the_failed_session() {
    let rig = Rig::start(false);
    let full = rig.connect("device");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    full.client.send(Event::Text("hold".into()));
    let release = rig.blocked("input");
    for _ in 0..1100 {
        full.client.send(Event::Scroll { dx: 0., dy: 1. });
    }
    full.closed.recv_timeout(WAIT).expect("a full worker must close QUIC while still blocked");
    assert_eq!(full.client.close_code(), Some(1));
    release.send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("input")));
    assert!(matches!(rig.next(), Seen::BackendDropped));
    assert!(matches!(rig.next(), Seen::Left));

    let failed = rig.connect("device");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    failed.client.send(Event::Text("fail".into()));
    failed.closed.recv_timeout(WAIT).expect("panic without follow-up input must close QUIC");
    assert_eq!(failed.client.close_code(), Some(1));
    assert!(matches!(rig.next(), Seen::BackendDropped));
    assert!(matches!(rig.next(), Seen::Left));
    let ok = rig.connect("device");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    ok.client.send(KEY);
    assert!(matches!(rig.next(), Seen::Input(_, KEY, _)));
    rig.host.stop();
    assert!(matches!(rig.rx.recv_timeout(WAIT), Ok(Seen::BackendDropped)));
    let next = rig.rx.recv_timeout(WAIT).unwrap();
    if matches!(next, Seen::Left) {
        assert!(matches!(rig.rx.recv_timeout(WAIT), Ok(Seen::HandlerDropped)));
    } else {
        assert!(matches!(next, Seen::HandlerDropped));
    }
}
