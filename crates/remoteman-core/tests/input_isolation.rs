//! One real loopback connection per mode. The test clock advances at each
//! timestamp and each release, so no wall-time threshold decides the result.
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{OnceLock, mpsc};
use std::thread::{self, ThreadId};
use std::time::Duration;

use remoteman_core::host::{
    Accept, ClickSample, ClientInfo, Host, HostHandler, HostOptions, InputBackend, InputStamp, Link,
};
use remoteman_core::ffi::{rm_client_button_at, rm_client_pointer_to_tracked};
use remoteman_core::{
    Button, Chroma, Client, Codec, Display, Event, Frame, Handler, InputMode, Message, Mode, Options, StreamInfo,
};

fn test_input_mode() -> InputMode {
    let predict = std::env::var("RM_CURSOR_PREDICT").map_or(true, |v| v == "1");
    let clicks = predict && ["RM_CURSOR_CLICK", "RM_CURSOR_ADAPT", "RM_CURSOR_QUALITY"]
        .iter().all(|key| std::env::var(key).as_deref() != Ok("0"));
    if clicks {
        InputMode::Clicks
    } else if predict {
        InputMode::Motion
    } else if std::env::var("RM_INPUT_PREVIEW").as_deref() == Ok("1") {
        InputMode::Ordered
    } else {
        InputMode::Legacy
    }
}

const WAIT: Duration = Duration::from_secs(5);
const MODE: Mode = Mode {
    codec: Codec::Hevc,
    chroma: Chroma::C420,
    depth: 8,
};
const SCREEN: Display = Display {
    width: 640,
    height: 480,
    scale: 1.0,
    refresh: 60,
    placement: remoteman_core::Placement::Only,
    hdr: false,
    headroom: 0.0,
};
static TICK: AtomicI64 = AtomicI64::new(1);
static TICKS: OnceLock<mpsc::Sender<i64>> = OnceLock::new();

fn clock() -> i64 {
    let t = TICK.fetch_add(1, Ordering::SeqCst);
    let _ = TICKS.get().unwrap().send(t);
    t
}

#[derive(Debug)]
enum Seen {
    Blocked(ThreadId),
    Event(ThreadId, InputStamp, Event),
    Released(ThreadId, Event),
    Wake(Option<u64>),
    WorkerDropped,
    Left,
}

struct Recorder {
    tx: mpsc::Sender<Seen>,
    link: Link,
    pending: Option<InputStamp>,
    worker: bool,
}
impl Drop for Recorder {
    fn drop(&mut self) {
        if self.worker {
            let _ = self.tx.send(Seen::WorkerDropped);
        }
    }
}
impl InputBackend for Recorder {
    fn release_input(&mut self, up: Event) {
        assert!(self.pending.is_none());
        self.tx.send(Seen::Released(thread::current().id(), up)).unwrap();
    }
    fn begin_input(&mut self, s: InputStamp) {
        assert!(self.pending.replace(s).is_none());
        assert!(s.recv < s.queued && s.queued < s.dequeued);
    }
    fn input(&mut self, event: Event) {
        if matches!(event, Event::PointerBy { .. } | Event::PointerTo { .. }) {
            assert_eq!(self.link.cursor_motion(), None);
        }
        self.tx
            .send(Seen::Event(thread::current().id(), self.pending.unwrap(), event))
            .unwrap();
    }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> {
        self.input(Event::Button { button, down: true });
        Some(ClickSample {
            before: probe.then_some([0.25, 0.5]),
            after: [0.25, 0.5],
        })
    }
    fn end_input(&mut self) {
        assert!(self.pending.take().is_some());
    }
    fn pointer_moved(&mut self) {
        assert!(self.pending.is_none());
        self.tx.send(Seen::Wake(self.link.cursor_motion())).unwrap();
    }
}

struct Desk {
    worker: bool,
    tx: mpsc::Sender<Seen>,
    resume: mpsc::Receiver<()>,
    local: Option<Recorder>,
}

impl HostHandler for Desk {
    fn release_input(&mut self, up: Event) {
        self.local.as_mut().unwrap().release_input(up);
    }
    fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
        self.local = Some(Recorder {
            tx: self.tx.clone(),
            link,
            pending: None,
            worker: self.worker,
        });
        Ok(Accept {
            mode: MODE,
            width: SCREEN.width,
            height: SCREEN.height,
            refresh: SCREEN.refresh,
            colour: "bt709".into(),
            sdr_white: 0,
            peak: 0,
        })
    }
    fn input_backend(&mut self) -> Option<Box<dyn InputBackend>> {
        if self.worker {
            Some(Box::new(self.local.take().unwrap()))
        } else {
            None
        }
    }
    fn keyframe(&mut self) {}
    fn input_clock(&self) -> Option<fn() -> i64> {
        Some(clock)
    }
    fn begin_input(&mut self, s: InputStamp) {
        self.local.as_mut().unwrap().begin_input(s);
    }
    fn input(&mut self, e: Event) {
        self.local.as_mut().unwrap().input(e);
    }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> {
        self.local.as_mut().unwrap().click(button, probe)
    }
    fn end_input(&mut self) {
        self.local.as_mut().unwrap().end_input();
    }
    fn pointer_moved(&mut self) {
        self.local.as_mut().unwrap().pointer_moved();
    }
    fn message(&mut self, m: &Message) {
        if matches!(m, Message::Clipboard { on: false } | Message::Configure { .. }) {
            self.tx.send(Seen::Blocked(thread::current().id())).unwrap();
            let _ = self.resume.recv_timeout(WAIT);
        }
    }
    fn left(&mut self) {
        self.local.take();
        let _ = self.tx.send(Seen::Left);
    }
}

struct Viewer(mpsc::Sender<(u64, u64, Option<[f32; 2]>)>);
impl Handler for Viewer {
    fn stream(&mut self, _: &StreamInfo) {}
    fn frame(&mut self, _: &Frame, _: Option<i64>) {}
    fn closed(&mut self, _: &str) {}
    fn message(&mut self, m: &Message) {
        if let Message::CursorClick {
            click, motion, before, ..
        } = m
        {
            self.0.send((*click, *motion, *before)).unwrap();
        }
    }
}

fn exercise(worker: bool, ticks: &mpsc::Receiver<i64>) {
    let dir = tempfile::tempdir().unwrap();
    let (tx, log) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let (clicks, receipt) = mpsc::channel();
    let host = Host::start(
        HostOptions {
            input_mode: test_input_mode(),
            listen: "127.0.0.1:0".parse().unwrap(),
            state: dir.path().join("host"),
            name: "host".into(),
            os: "windows".into(),
            features: vec!["video".into(), "input".into(), "cursor".into(), "clipboard".into()],
            pair: true,
            test_drop_one_in: None,
            wan_relay: None,
        },
        Desk {
            worker,
            tx,
            resume,
            local: None,
        },
    )
    .unwrap();
    let client = Client::connect(
        Options {
            input_mode: test_input_mode(),
            host: host.address.to_string(),
            state: dir.path().join("client"),
            pair: true,
            name: "viewer".into(),
            display: SCREEN,
            decoders: vec![MODE],
            test_drop_one_in: None,
            test_delay_lost_ms: None,
            cursor: true,
            unlock: None,
            attach_only: false,
            wan_relay: None, expect_fingerprint: None,
        },
        Viewer(clicks),
    )
    .unwrap();
    let has = |name| client.host_features.iter().any(|f| f == name);
    let ordered = has("input_preview_v1");
    let numbered = has("cursor_motion_v1");
    let feedback = has("cursor_click_v1");
    let mode = test_input_mode();
    let expect_motion = mode >= InputMode::Motion;
    let expect_clicks = mode == InputMode::Clicks;
    assert_eq!(numbered, expect_motion);
    assert_eq!(has("cursor_absolute_v1"), expect_motion);
    assert_eq!(feedback, expect_clicks);
    assert_eq!(ordered, mode >= InputMode::Ordered);
    let next = || log.recv_timeout(WAIT).unwrap();
    let abs = Event::PointerTo { x: 0.5, y: 0.5 };
    let mut input_thread = None;
    for (index, message) in [
        Message::Clipboard { on: false },
        Message::Configure {
            display: Some(Display { width: 800, ..SCREEN }),
            bitrate: None,
            decoders: None,
            adapt: None,
            gaming: None,
        },
    ]
    .into_iter()
    .enumerate()
    {
        client.send_message(message);
        let Seen::Blocked(handler) = next() else {
            panic!("expected blocked handler")
        };
        ticks.try_iter().for_each(drop);
        // A free pointer move has no early copy. Observe its stream read and admission.
        client.send(abs.clone());
        let motion = if ordered { index as u64 + 1 } else { 0 };
        let recv = ticks.recv_timeout(WAIT).unwrap();
        let queued = ticks.recv_timeout(WAIT).unwrap();
        let bypass = worker && index == 0;
        let resume = || {
            let mark = TICK.fetch_add(1, Ordering::SeqCst);
            release.send(()).unwrap();
            mark
        };
        let mark = (!bypass).then(resume);
        let Seen::Event(id, s, e) = next() else {
            panic!("missing move")
        };
        assert_eq!((recv, queued, &e), (s.recv, s.queued, &abs));
        assert_eq!(s.route, "stream");
        assert_eq!(id != handler, worker);
        assert_eq!(*input_thread.get_or_insert(id), id);
        assert_eq!(s.seq, motion);
        assert!(matches!(next(), Seen::Wake(id) if id == numbered.then_some(motion)));
        let mark = mark.unwrap_or_else(resume);
        assert_eq!(s.dequeued < mark, bypass);
        println!("worker={worker} control={index} input_before_release={bypass} ordered={ordered}");
    }
    // Both signs of a reversal, a drag, and a real repeated key down.
    let events = [
        Event::PointerBy { dx: 8., dy: 0. },
        Event::Button {
            button: Button::Left,
            down: true,
        },
        Event::PointerBy { dx: -8., dy: 0. },
        Event::Button {
            button: Button::Left,
            down: false,
        },
        Event::Key { usage: 4, down: true },
        Event::Key { usage: 4, down: true },
        Event::Key { usage: 4, down: false },
    ];
    if ordered {
        for event in &events {
            client.send(event.clone());
        }
    }
    for (i, event) in events.into_iter().enumerate() {
        if !ordered {
            client.send(event.clone());
        }
        let Seen::Event(id, s, actual) = next() else {
            panic!("missing input")
        };
        assert_eq!(Some(id), input_thread);
        assert_eq!(s.seq, if ordered { i as u64 + 3 } else { 0 });
        assert_eq!(actual, event);
        if matches!(event, Event::PointerBy { .. }) {
            let Seen::Wake(motion) = next() else {
                panic!("missing wake")
            };
            assert_eq!(motion, numbered.then_some(s.seq));
        }
    }
    if feedback {
        let probe = std::env::var("RM_CURSOR_PROBE").as_deref() == Ok("1");
        assert_eq!(
            receipt.recv_timeout(WAIT).unwrap(),
            (4, 3, probe.then_some([0.25, 0.5]))
        );
    }
    // Both button edges must stay adjacent to their own move, even if a key
    // source races them. Stream IDs also exist on preview-only connections.
    let pairs = thread::scope(|scope| {
        let keys = scope.spawn(|| {
            for down in [true, false] {
                client.send(Event::Key { usage: 5, down });
            }
        });
        let pairs = [(0.25, true), (0.75, false)].map(|(x, down)| {
            let mut motion = u64::MAX;
            // SAFETY: both client and writable output live through the call.
            let click = unsafe { rm_client_button_at(&client, x, 0.5, 1, down.into(), &mut motion) };
            (x, down, motion, click)
        });
        keys.join().unwrap();
        pairs
    });
    let mut pairs = pairs.into_iter();
    let mut keys = [true, false].into_iter();
    let mut seq = 10;
    while seq < 16 {
        let Seen::Event(_, s, event) = next() else { panic!("missing input") };
        assert_eq!(s.seq, if ordered { seq } else { 0 });
        seq += 1;
        if let Event::Key { usage: 5, down } = event {
            assert_eq!(keys.next(), Some(down));
            continue;
        }
        let (x, down, motion, click) = pairs.next().unwrap();
        assert_eq!(event, Event::PointerTo { x, y: 0.5 });
        assert_eq!(s.seq, motion);
        assert!(matches!(next(), Seen::Wake(id) if id == numbered.then_some(motion)));
        let Seen::Event(_, b, button) = next() else { panic!("missing button") };
        assert_eq!(button, Event::Button { button: Button::Right, down });
        assert_eq!(b.seq, if ordered { seq } else { 0 });
        seq += 1;
        assert_eq!(click, if feedback && down { b.seq } else { 0 });
        if click != 0 {
            let (ack, position, _) = receipt.recv_timeout(WAIT).unwrap();
            assert_eq!((ack, position), (click, motion));
        }
    }
    assert!(pairs.next().is_none() && keys.next().is_none());
    // The worker may collapse pending desktop positions. Observe each one
    // before submitting the next so this test isolates the two QUIC routes.
    for x in [0.125, 0.875] {
        // SAFETY: the connected client lives through the call.
        let motion = unsafe { rm_client_pointer_to_tracked(&client, x, 0.5) };
        assert_eq!(motion, if ordered { seq } else { 0 });
        seq += 1;
        let Seen::Event(id, s, event) = next() else { panic!("missing tracked move") };
        assert_eq!(Some(id), input_thread);
        assert_eq!(event, Event::PointerTo { x, y: 0.5 });
        assert_eq!(s.seq, motion);
        assert!(s.route == "stream" || (numbered && s.route == "preview"));
        assert!(matches!(next(), Seen::Wake(id) if id == numbered.then_some(motion)));
        println!("worker={worker} tracked={motion} route={}", s.route);
    }
    let shift = |down| Event::Key { usage: 0xe1, down };
    client.send(shift(true));
    assert!(matches!(next(), Seen::Event(_, _, event) if event == shift(true)));
    let fp = host.devices().into_iter().find(|d| d.connected).unwrap().fingerprint;
    host.set_permissions(&fp, remoteman_core::host::Permissions { input: false, ..Default::default() }).unwrap();
    assert!(matches!(next(), Seen::Released(id, event) if Some(id) == input_thread && event == shift(false)));
    client.close();
    if worker {
        assert!(matches!(next(), Seen::WorkerDropped));
    }
    assert!(matches!(next(), Seen::Left));
    host.stop();
    assert!(log.try_recv().is_err() && receipt.try_recv().is_err());
}

#[test]
fn input_isolated_from_clipboard_but_serialized_with_resize() {
    let (tx, ticks) = mpsc::channel();
    TICKS.set(tx).unwrap();
    for worker in [false, true] {
        exercise(worker, &ticks);
    }
}
