//! End-to-end check that high-rate `PointerBy` moves and analog-only `Gamepad` updates travel
//! over QUIC datagrams when the host advertises `input_datagram`, while discrete button changes
//! stay on the reliable input stream.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use remoteman_core::host::{Accept, ClientInfo, Host, HostHandler, HostOptions, Link};
use remoteman_core::{Chroma, Client, Codec, Display, Event, Frame, Handler, Mode, Options, StreamInfo};

const MODE: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };

struct Sink {
    events: Arc<Mutex<Vec<Event>>>,
}

impl HostHandler for Sink {
    fn connected(&mut self, _client: &ClientInfo, _link: Link) -> Result<Accept, String> {
        Ok(Accept { mode: MODE, width: 1280, height: 720, refresh: 60, colour: "bt709".into(), sdr_white: 0, peak: 0 })
    }

    fn keyframe(&mut self) {}

    fn input(&mut self, event: Event) {
        self.events.lock().unwrap().push(event);
    }

    fn left(&mut self) {}
}

struct NoopClient;
impl Handler for NoopClient {
    fn stream(&mut self, _info: &StreamInfo) {}
    fn frame(&mut self, _frame: &Frame, _age_us: Option<i64>) {}
    fn closed(&mut self, _reason: &str) {}
}

#[test]
fn pointer_by_and_analog_gamepad_arrive_via_input_datagrams() {
    let dir = std::env::temp_dir().join(format!("rm-input-dgram-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let host_dir = dir.join("host");
    let client_dir = dir.join("client");
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::create_dir_all(&client_dir).unwrap();

    let received = Arc::new(Mutex::new(Vec::<Event>::new()));
    let host = Host::start(
        HostOptions {
            listen: "127.0.0.1:0".parse().unwrap(),
            state: host_dir,
            name: "test-host".into(),
            os: "macos".into(),
            features: vec!["video".into(), "input".into(), "gamepad".into()],
            pair: true,
            input_mode: Default::default(),
            test_drop_one_in: None,
            wan_relay: None,
        },
        Sink { events: received.clone() },
    )
    .unwrap();

    let client = Client::connect(
        Options {
            host: host.address.to_string(),
            state: client_dir,
            pair: true,
            name: "test-client".into(),
            display: Display { width: 1280, height: 720, scale: 1.0, refresh: 60, placement: Default::default(), hdr: false, headroom: 0.0 },
            decoders: vec![MODE],
            input_mode: Default::default(),
            test_drop_one_in: None,
            test_delay_lost_ms: None,
            cursor: false,
            unlock: None,
            attach_only: false,
            wan_relay: None, expect_fingerprint: None,
        },
        NoopClient,
    )
    .unwrap();
    assert!(client.host_has_input_datagrams(), "host with input should advertise input_datagram");

    // 100 relative moves summing to (+250.0, -125.0)
    for _ in 0..100 {
        client.send(Event::PointerBy { dx: 2.5, dy: -1.25 });
    }
    // Discrete gamepad connect + A pressed (reliable), then analog stick sweep (datagram), then A released (reliable)
    client.send(Event::Gamepad { pad: 0, flags: 1, buttons: 0x1000, left_trigger: 0.0, right_trigger: 0.0, left_x: 0.0, left_y: 0.0, right_x: 0.0, right_y: 0.0 });
    client.send(Event::Gamepad { pad: 0, flags: 1, buttons: 0x1000, left_trigger: 0.0, right_trigger: 0.5, left_x: 0.75, left_y: -0.25, right_x: 0.0, right_y: 0.0 });
    client.send(Event::Gamepad { pad: 0, flags: 1, buttons: 0x0000, left_trigger: 0.0, right_trigger: 0.0, left_x: 0.0, left_y: 0.0, right_x: 0.0, right_y: 0.0 });

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let evs = received.lock().unwrap();
        let sum_x: f32 = evs.iter().filter_map(|e| match e { Event::PointerBy { dx, .. } => Some(*dx), _ => None }).sum();
        let has_release = evs.iter().any(|e| matches!(e, Event::Gamepad { buttons: 0, .. }));
        if (sum_x - 250.0).abs() < 0.01 && has_release {
            break;
        }
        drop(evs);
        std::thread::sleep(Duration::from_millis(10));
    }

    let evs = received.lock().unwrap().clone();
    let (sum_x, sum_y) = evs.iter().fold((0.0f32, 0.0f32), |(sx, sy), e| match e {
        Event::PointerBy { dx, dy } => (sx + *dx, sy + *dy),
        _ => (sx, sy),
    });
    assert!((sum_x - 250.0).abs() < 0.01, "expected sum_x=250.0, got {sum_x}");
    assert!((sum_y - (-125.0)).abs() < 0.01, "expected sum_y=-125.0, got {sum_y}");
    assert!(evs.iter().any(|e| matches!(e, Event::Gamepad { buttons: 0x1000, left_x, .. } if (*left_x - 0.75).abs() < 0.001)));
    assert!(evs.iter().any(|e| matches!(e, Event::Gamepad { buttons: 0, .. })));

    client.close();
    host.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
