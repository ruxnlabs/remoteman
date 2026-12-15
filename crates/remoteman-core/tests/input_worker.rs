//! Real QUIC on loopback. No desktop, no injection.
use std::sync::{
    OnceLock,
    atomic::{AtomicI64, Ordering},
    mpsc,
};
use std::thread::{self, ThreadId};
use std::time::Duration;

use remoteman_core::host::{
    Accept, ClickSample, ClientInfo, Host, HostHandler, HostOptions, InputBackend, InputStamp, Link, Permissions,
    SecondDevice,
};
use remoteman_core::{Button, Chroma, Client, Codec, Display, Event, Frame, Handler, Message, Mode, Options, StreamInfo};

const WAIT: Duration = Duration::from_secs(5);
const MODE: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };
const KEY: Event = Event::Key { usage: 4, down: true };

static TICKS: AtomicI64 = AtomicI64::new(1);
static CLOCK: OnceLock<mpsc::Sender<i64>> = OnceLock::new();
fn tick() -> i64 {
    let n = TICKS.fetch_add(1, Ordering::SeqCst);
    let _ = CLOCK.get().unwrap().send(n);
    n
}

#[derive(Debug)]
enum Seen {
    Connected(ThreadId),
    Blocked(&'static str, mpsc::Sender<()>),
    Returned(&'static str),
    Input(ThreadId, Event, Option<InputStamp>),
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
}

impl HostHandler for Desk {
    fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
        self.link = Some(link);
        self.tx.send(Seen::Connected(thread::current().id())).unwrap();
        Ok(Accept { mode: MODE, width: 640, height: 480, refresh: 60, colour: "bt709".into(), sdr_white: 0, peak: 0 })
    }
    fn input_backend(&mut self) -> Option<Box<dyn InputBackend>> {
        Some(Box::new(Backend { tx: self.tx.clone(), link: self.link.take().unwrap(), stamp: None }))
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
    link: Link,
    stamp: Option<InputStamp>,
}
impl InputBackend for Backend {
    fn begin_input(&mut self, stamp: InputStamp) {
        assert!(self.stamp.replace(stamp).is_none());
        assert!(stamp.recv < stamp.queued && stamp.queued < stamp.dequeued);
    }
    fn end_input(&mut self) {
        assert!(self.stamp.take().is_some());
    }
    fn input(&mut self, event: Event) {
        match &event {
            Event::Text(s) if s == "hold" => return block(&self.tx, "input"),
            Event::Text(s) if s == "fail" => panic!("test backend failure"),
            Event::PointerBy { .. } => assert_eq!(self.link.cursor_motion(), None),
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
}
struct Device {
    client: Client,
    closed: mpsc::Receiver<String>,
    clicks: mpsc::Receiver<Message>,
}

impl Rig {
    fn start(timed: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let host = Host::start(
            HostOptions {
                listen: "127.0.0.1:0".parse().unwrap(),
                state: dir.path().join("host"),
                name: "host".into(),
                os: "windows".into(),
                features: vec!["video".into(), "input".into(), "cursor".into()],
                pair: true,
                test_drop_one_in: None,
                wan_relay: None,
            },
            Desk { tx, link: None, timed },
        )
        .unwrap();
        Self { host, dir, rx }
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
                wan_relay: None,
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
        ("configure", Message::Configure { display: None, bitrate: Some(1_000_000), decoders: None, adapt: None }),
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
    rig.host.tell_handler(Message::Configure { display: None, bitrate: None, decoders: None, adapt: None });
    rig.blocked("configure").send(()).unwrap();
    assert!(matches!(rig.next(), Seen::Returned("configure")));
    d.client.close();
    assert!(matches!(rig.next(), Seen::BackendDropped));
    assert!(matches!(rig.next(), Seen::Left));
    rig.host.stop();
    assert!(matches!(rig.rx.recv_timeout(WAIT), Ok(Seen::HandlerDropped)));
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
        replacement.client.send(Event::Display(0));
        assert!(matches!(rig.next(), Seen::Input(id, Event::Display(0), _) if id != worker));
    });
}

#[test]
fn overflow_and_panic_close_only_the_failed_session() {
    let rig = Rig::start(false);
    let full = rig.connect("device");
    assert!(matches!(rig.next(), Seen::Connected(_)));
    full.client.send(Event::Text("hold".into()));
    let release = rig.blocked("input");
    for _ in 0..300 {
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
