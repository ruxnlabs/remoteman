//! A desktop where nothing moves sends a frame and then nothing. Whatever of that last frame the
//! network loses must still reach the client: no later frame comes for it to notice the loss by.

use std::sync::mpsc;
use std::time::Duration;

use remoteman_core::host::{Accept, ClickSample, ClientInfo, Host, HostHandler, HostOptions, Link};
use remoteman_core::{Button, Chroma, Client, Codec, Display, Event, Frame, Handler, Message, Mode, Options, StreamInfo};

const MODE: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };

fn accept() -> Accept {
    Accept { mode: MODE, width: 640, height: 480, refresh: 60, colour: "bt709".into(), sdr_white: 0, peak: 0 }
}

type InjectedButton = (Button, bool, f32, Option<u64>);

/// Hands its link to the test, and counts what the client asks for.
struct Desk {
    motion: Option<Link>,
    position: f32,
    clicked: mpsc::Sender<InjectedButton>,
    links: mpsc::Sender<Link>,
    asked: mpsc::Sender<&'static str>,
}

impl HostHandler for Desk {
    fn connected(&mut self, _client: &ClientInfo, link: Link) -> Result<Accept, String> {
        self.motion = Some(link.clone());
        let _ = self.links.send(link);
        Ok(accept())
    }
    fn keyframe(&mut self) {
        let _ = self.asked.send("keyframe");
    }
    fn lost(&mut self, _first: u32, _last: u32) {
        let _ = self.asked.send("lost");
    }
    fn input(&mut self, event: Event) {
        let link = self.motion.as_ref().unwrap();
        match event {
            Event::PointerBy { dx, .. } => {
                assert_eq!(link.cursor_motion(), None, "unstable sample acknowledged");
                link.cursor_at_motion(0., 0., true, None);
                // A synthetic two-speed desktop for the Swift replay.
                self.position += if dx.abs() >= 10. { 2. * dx } else { dx };
            }
            Event::Button { button, down } => {
                let id = link.cursor_motion();
                let _ = self.clicked.send((button, down, self.position, id));
                link.cursor_at_motion(self.position / 640., 0.5, true, id);
            }
            _ => {}
        }
    }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> {
        // Simulate a distinct pre-injection position, and a failed sample
        // on the other button. Neither may affect the injected event.
        let before = probe.then(|| match button {
            Button::Right => [f32::NAN, 0.5],
            _ => [(self.position - 1.) / 640., 0.25],
        });
        self.input(Event::Button { button, down: true });
        Some(ClickSample { before, after: [self.position / 640., 0.5] })
    }
    fn pointer_moved(&mut self) {
        let link = self.motion.as_ref().unwrap();
        let id = link.cursor_motion().expect("sampler woken before publication");
        link.cursor_at_motion(self.position / 640., 0.5, true, Some(id));
    }
    fn left(&mut self) {}
}

#[derive(Debug, PartialEq)]
enum Seen {
    Motion(f32, u64),
    Cursor(f32, f32, bool),
    Stream(u16),
    Frame(u32, Vec<u8>),
    Stream2(u16),
    Frame2(u32, bool),
}

struct Screen(mpsc::Sender<Seen>, mpsc::Sender<Message>);

impl Handler for Screen {
    fn message(&mut self, message: &Message) {
        if matches!(message, Message::CursorClick { .. }) {
            let _ = self.1.send(message.clone());
        }
    }
    fn cursor_at_motion(&mut self, x: f32, y: f32, visible: bool, motion: Option<u64>) {
        if let Some(id) = motion {
            let _ = self.0.send(Seen::Motion(x * 640., id));
        } else {
            self.cursor_at(x, y, visible);
        }
    }
    fn cursor_at(&mut self, x: f32, y: f32, visible: bool) {
        let _ = self.0.send(Seen::Cursor(x, y, visible));
    }
    fn stream(&mut self, info: &StreamInfo) {
        let _ = self.0.send(Seen::Stream(info.epoch));
    }
    fn frame(&mut self, frame: &Frame, _age_us: Option<i64>) {
        let _ = self.0.send(Seen::Frame(frame.number, frame.data.clone()));
    }
    fn stream2(&mut self, info: &StreamInfo) {
        let _ = self.0.send(Seen::Stream2(info.epoch));
    }
    fn frame2(&mut self, frame: &Frame, _age_us: Option<i64>) {
        let _ = self.0.send(Seen::Frame2(frame.number, frame.key));
    }
    fn closed(&mut self, _reason: &str) {}
}

struct Pair {
    clicked: mpsc::Receiver<InjectedButton>,
    receipts: mpsc::Receiver<Message>,
    dir: std::path::PathBuf,
    host: Host,
    client: Client,
    link: Link,
    seen: mpsc::Receiver<Seen>,
    asked: mpsc::Receiver<&'static str>,
}

fn pair(name: &str, drop_one_in: Option<u32>) -> Pair {
    let dir = std::env::temp_dir().join(format!("remoteman-still-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (links, link) = mpsc::channel();
    let (asked_tx, asked) = mpsc::channel();
    let (click_tx, clicked) = mpsc::channel();
    let (receipt_tx, receipts) = mpsc::channel();
    let predict = matches!(name, "prediction" | "clicks" | "same-motion");
    let features = if predict { vec!["video".into(), "input".into(), "cursor".into()] } else { vec!["video".into()] };
    let host = Host::start(HostOptions {
        listen: "127.0.0.1:0".parse().unwrap(), state: dir.join("host"), name: "desk".into(),
        os: if predict { "windows" } else { "test" }.into(), features, pair: true, test_drop_one_in: drop_one_in, wan_relay: None,
    }, Desk { links, asked: asked_tx, motion: None, position: 320., clicked: click_tx }).unwrap();
    let (tx, seen) = mpsc::channel();
    let client = Client::connect(
        Options {
            host: host.address.to_string(),
            state: dir.join("device"),
            name: "device".into(),
            pair: true,
            display: Display { width: 640, height: 480, scale: 1.0, refresh: 60, placement: Default::default(), hdr: false, headroom: 0.0 },
            decoders: vec![MODE],
            test_drop_one_in: None,
            test_delay_lost_ms: None,
            cursor: name == "cursor" || predict,
            unlock: None,
            attach_only: false,
            wan_relay: None,
        },
        Screen(tx, receipt_tx),
    )
    .unwrap();
    let link = link.recv_timeout(Duration::from_secs(5)).unwrap();
    Pair { dir, host, client, link, seen, asked, clicked, receipts }
}

impl Pair {
    fn end(self) {
        self.client.close();
        self.host.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "run with RM_CURSOR_PREDICT=1")]
fn cursor_motion_reconciles_at_the_click() {
    let p = pair("prediction", None);
    let timeout = Duration::from_secs(2);
    assert!(matches!(p.seen.recv_timeout(timeout), Ok(Seen::Stream(_))));
    assert!(p.client.host_features.iter().any(|f| f == "cursor_motion_v1"));
    assert_eq!(p.link.cursor_motion(), Some(0));
    p.link.cursor_at_motion(0.5, 0.5, true, p.link.cursor_motion());
    assert_eq!(p.seen.recv_timeout(timeout).unwrap(), Seen::Motion(320., 0));
    for (down, dx, expected, order) in [(true, 8., 328., 2), (false, -8., 320., 5)] {
        p.client.send(Event::Key { usage: 4, down });
        let id = p.client.pointer_by_tracked(dx, 0.);
        assert_eq!(id, order);
        if down {
            let numbered = p.client.host_features.iter().any(|f| f == "cursor_click_v1");
            assert_eq!(p.client.button_tracked(Button::Left), if numbered { 3 } else { 0 });
        } else {
            p.client.send(Event::Button { button: Button::Left, down });
        }
        assert_eq!(p.clicked.recv_timeout(timeout).unwrap(), (Button::Left, down, expected, Some(id)));
        assert_eq!(p.seen.recv_timeout(timeout).unwrap(), Seen::Motion(expected, id));
    }
    assert!(p.clicked.recv_timeout(Duration::from_millis(25)).is_err());
    if std::env::var("RM_CURSOR_CLICK").as_deref() == Ok("0") {
        assert!(!p.client.host_features.iter().any(|f| f == "cursor_click_v1"));
        assert!(p.receipts.try_recv().is_err());
    }
    p.end();
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "run with RM_CURSOR_PREDICT=1")]
fn cursor_click_receipts() {
    let p = pair("clicks", None);
    let timeout = Duration::from_secs(2);
    let Seen::Stream(epoch) = p.seen.recv_timeout(timeout).unwrap() else { panic!("missing stream") };
    for feature in ["cursor_motion_v1", "cursor_click_v1"] {
        assert!(p.client.host_features.iter().any(|f| f == feature), "missing {feature}");
    }

    // Queue invalid messages on the same reliable stream before the valid ones.
    for (sample, click, motion, x) in [(epoch.wrapping_sub(1), 3, 2, 0.3), (epoch, 2, 2, 0.4), (epoch, 3, 2, 1.)] {
        p.link.send_message(Message::CursorClick { epoch: sample, click, motion, x, y: 0.5, before: Some([0.1, 0.2]) });
    }
    // Reverse before the release, without waiting for any cursor samples or receipts.
    p.client.send(Event::Key { usage: 4, down: true });
    assert_eq!(p.client.pointer_by_tracked(10., 0.), 2);
    assert_eq!(p.client.button_tracked(Button::Left), 3);
    assert_eq!(p.client.pointer_by_tracked(-10., 0.), 4);
    p.client.send(Event::Button { button: Button::Left, down: false });
    p.client.send(Event::Key { usage: 4, down: false });
    // Two distinct presses share the last motion, even across intervening releases.
    assert_eq!(p.client.button_tracked(Button::Right), 7);
    p.client.send(Event::Button { button: Button::Right, down: false });
    assert_eq!(p.client.button_tracked(Button::Left), 9);
    p.client.send(Event::Button { button: Button::Left, down: false });

    for expected in [
        (Button::Left, true, 340., Some(2)),
        (Button::Left, false, 320., Some(4)),
        (Button::Right, true, 320., Some(4)),
        (Button::Right, false, 320., Some(4)),
        (Button::Left, true, 320., Some(4)),
        (Button::Left, false, 320., Some(4)),
    ] {
        assert_eq!(p.clicked.recv_timeout(timeout).unwrap(), expected);
    }
    let probe = std::env::var("RM_CURSOR_PROBE").as_deref() == Ok("1");
    for (click, motion, x) in [(3, 2, 340.), (7, 4, 320.), (9, 4, 320.)] {
        let before = (probe && click != 7).then_some([(x - 1.) / 640., 0.25]);
        assert_eq!(p.receipts.recv_timeout(timeout).unwrap(), Message::CursorClick {
            epoch, click, motion, x: x / 640., y: 0.5, before,
        });
    }
    assert_eq!(p.receipts.recv_timeout(Duration::from_millis(50)), Err(mpsc::RecvTimeoutError::Timeout));
    assert_eq!(p.clicked.try_recv(), Err(mpsc::TryRecvError::Empty));
    p.end();
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "run with RM_CURSOR_PREDICT=1")]
fn cursor_same_motion_only_reports_a_changed_position_after_down() {
    let p = pair("same-motion", None);
    let timeout = Duration::from_secs(2);
    assert!(matches!(p.seen.recv_timeout(timeout), Ok(Seen::Stream(_))));
    assert_eq!(p.client.pointer_by_tracked(8., 0.), 1);
    assert_eq!(p.seen.recv_timeout(timeout).unwrap(), Seen::Motion(328., 1));
    assert_eq!(p.client.button_tracked(Button::Left), 2);
    assert!(p.receipts.recv_timeout(timeout).is_ok());
    // Simulate a later OS poll, first at rest, then after a desktop-side change.
    // No new input. The datagram carries only a motion ID, never a click ID.
    assert_eq!(p.link.cursor_motion(), Some(1));
    p.link.cursor_at_motion(328. / 640., 0.5, true, p.link.cursor_motion());
    assert_eq!(p.seen.recv_timeout(Duration::from_millis(25)), Err(mpsc::RecvTimeoutError::Timeout));
    p.link.cursor_at_motion(329. / 640., 0.5, true, p.link.cursor_motion());
    assert_eq!(p.seen.recv_timeout(timeout).unwrap(), Seen::Motion(329., 1));
    assert_eq!(p.clicked.recv_timeout(timeout).unwrap(), (Button::Left, true, 328., Some(1)));
    assert_eq!(p.clicked.try_recv(), Err(mpsc::TryRecvError::Empty));
    p.end();
}

#[test]
#[ignore = "set RM_CURSOR_SWIFT_TEST to the Mac cursor-feedback test executable"]
fn cursor_swift_loopback() {
    let dir = tempfile::tempdir().unwrap();
    let (links, link) = mpsc::channel();
    let (clicked, clicks) = mpsc::channel();
    let host = Host::start(HostOptions {
        listen: "127.0.0.1:0".parse().unwrap(), state: dir.path().join("host"), name: "test".into(),
        os: "windows".into(), features: vec!["video".into(), "input".into(), "cursor".into()],
        pair: true, test_drop_one_in: None, wan_relay: None,
    }, Desk { links, asked: mpsc::channel().0, motion: None, position: 320., clicked }).unwrap();
    let mut viewer = std::process::Command::new(std::env::var_os("RM_CURSOR_SWIFT_TEST").unwrap())
        .arg(host.address.to_string()).arg(dir.path().join("viewer")).spawn().unwrap();
    let timeout = Duration::from_secs(5);
    let link = link.recv_timeout(timeout).unwrap();
    link.cursor_at_motion(0.5, 0.5, true, link.cursor_motion());
    assert!(viewer.wait().unwrap().success());
    assert_eq!(clicks.recv_timeout(timeout).unwrap(), (Button::Left, true, 328., Some(2)));
    assert_eq!(clicks.recv_timeout(timeout).unwrap(), (Button::Left, false, 320., Some(5)));
    assert_eq!(clicks.recv_timeout(timeout).unwrap(), (Button::Left, true, 340., Some(15)));
    assert_eq!(clicks.recv_timeout(timeout).unwrap(), (Button::Left, false, 320., Some(17)));
    assert!(clicks.try_recv().is_err());
    host.stop();
}

#[test]
fn cursor_repeats_are_not_presented_twice() {
    let p = pair("cursor", None);
    let timeout = Duration::from_secs(2);
    assert!(matches!(p.seen.recv_timeout(timeout), Ok(Seen::Stream(_))));
    p.link.cursor_at(0.25, 0.5, true);
    assert_eq!(p.seen.recv_timeout(timeout).unwrap(), Seen::Cursor(0.25, 0.5, true));
    std::thread::sleep(Duration::from_millis(12));
    p.link.cursor_at(0.25, 0.5, true);
    assert!(p.seen.recv_timeout(Duration::from_millis(30)).is_err());
    p.link.cursor_at(0.25, 0.5, false);
    assert_eq!(p.seen.recv_timeout(timeout).unwrap(), Seen::Cursor(0.25, 0.5, false));
    p.end();
}

/// The third frame is the last before the desktop goes still, and the network loses it whole.
/// No frame follows, so the client can't know there was one: the host has to see to it.
#[test]
fn the_last_frame_before_a_still_desktop_arrives_though_the_network_lost_it() {
    // Every third datagram is thrown away; each frame here is one datagram.
    let p = pair("last", Some(3));
    assert!(p.link.send_frame(b"zero", true, 1));
    assert!(p.link.send_frame(b"one", false, 2));
    assert!(p.link.send_frame(b"two", false, 3));
    let mut frames = Vec::new();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while frames.len() < 3 {
        match p.seen.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            Ok(Seen::Frame(n, data)) => frames.push((n, data)),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert_eq!(frames, [(0, b"zero".to_vec()), (1, b"one".to_vec()), (2, b"two".to_vec())], "the last frame never reached the client");
    // It was mended without the encoder being asked for anything.
    assert!(p.asked.try_recv().is_err());
    // And a frame that did arrive is not handed over twice when it is sent again.
    std::thread::sleep(Duration::from_millis(400));
    assert!(p.seen.try_recv().is_err(), "something was handed over twice");
    p.end();
}

/// The second display's first frame is a keyframe sent right behind the `stream` message that
/// says what it is, and the two travel apart. On a still desktop no other frame follows, so
/// it has to be shown whichever of the two arrives first.
#[test]
fn a_still_second_display_shows_its_first_frame() {
    for round in 0..40 {
        let p = pair(&format!("second-{round}"), None);
        assert!(p.link.send_frame(b"first", true, 1));
        let second = p.link.second();
        assert!(second.restart(accept()));
        assert!(second.send_frame(b"second", true, 2));
        let mut got = false;
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while let Ok(seen) = p.seen.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            if seen == Seen::Frame2(0, true) {
                got = true;
                break;
            }
        }
        assert!(got, "round {round}: the second display's only frame was never handed over");
        p.end();
    }
}

/// The same with a last frame of many datagrams of which the network loses some, at the
/// very start of a connection, while the datagram limit is still growing: the copy must fit
/// the pieces the client already holds.
#[test]
fn a_large_last_frame_is_completed_by_its_copy() {
    let p = pair("large", Some(3));
    let large: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    assert!(p.link.send_frame(b"zero", true, 1));
    assert!(p.link.send_frame(b"one", false, 2));
    assert!(p.link.send_frame(&large, false, 3));
    let mut last = None;
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while let Ok(seen) = p.seen.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
        if let Seen::Frame(2, data) = seen {
            last = Some(data);
            break;
        }
    }
    assert!(last.is_some_and(|data| data == large), "the last frame never arrived whole, or not as it was sent");
    p.end();
}

/// With parity (the core's client always asks for it) one datagram lost in a group costs
/// nothing: every frame arrives whole, in order, and the host is asked for nothing.
#[test]
fn a_fragment_lost_from_each_frame_is_rebuilt_from_parity() {
    // Frames of 20,000 bytes are some 17 data datagrams and 2 of parity; every 19th is thrown away.
    let p = pair("parity", Some(19));
    let frames: Vec<Vec<u8>> = (0..30u32).map(|n| (0..20_000u32).map(|i| ((i + n * 7) % 251) as u8).collect()).collect();
    for (n, f) in frames.iter().enumerate() {
        assert!(p.link.send_frame(f, n == 0, n as u64));
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut got = Vec::new();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while got.len() < frames.len() {
        match p.seen.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            Ok(Seen::Frame(n, data)) => got.push((n, data)),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert_eq!(got.len(), frames.len(), "frames went missing");
    for (n, data) in got {
        assert_eq!(data, frames[n as usize], "frame {n} came out wrong");
    }
    assert!(p.client.stats().repaired > 10, "parity rebuilt only {}", p.client.stats().repaired);
    assert_eq!(p.client.stats().lost, 0);
    assert!(p.asked.try_recv().is_err(), "the host was asked for a recovery frame");
    p.end();
}
