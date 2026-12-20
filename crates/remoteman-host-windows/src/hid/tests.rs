use super::regular::{Protocol, Route, Router};
use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const HD: Screen = Screen(1920, 1080);
const SHIFT: u16 = 0xe1;
const DOWN: Event = Event::ButtonAt {
    button: Button::Left,
    down: true,
    x: 0.25,
    y: 0.5,
};
const MOVE: Event = Event::PointerTo { x: 0.75, y: 0.25 };

#[derive(Default)]
struct Log {
    reports: RefCell<Vec<Report>>,
    nkro_reports: RefCell<Vec<NkroReport>>,
    active: Cell<bool>,
    blocked: Cell<Option<Pixel>>,
    cursor: Cell<Option<Pixel>>,
    beats: Cell<u32>,
    broken: Cell<bool>,
    drops: Cell<u32>,
}

struct Device(Rc<Log>);

impl Drop for Device {
    fn drop(&mut self) {
        self.0.drops.set(self.0.drops.get() + 1);
    }
}

impl Port for Device {
    fn write(&mut self, report: Report) -> bool {
        self.0.reports.borrow_mut().push(report);
        !self.0.broken.get()
    }

    fn write_nkro(&mut self, report: NkroReport) -> bool {
        self.0.nkro_reports.borrow_mut().push(report);
        !self.0.broken.get()
    }

    fn heartbeat(&mut self) -> bool {
        self.0.beats.set(self.0.beats.get() + 1);
        !self.0.broken.get()
    }
}

impl Target for Rc<Log> {
    fn valid(&self, point: Option<Pixel>) -> bool {
        self.active.get() && (point.is_none() || point != self.blocked.get())
    }

    fn cursor(&self) -> Option<Pixel> {
        self.cursor.get()
    }
}

type Trial = Session<Device, Rc<Log>>;

fn ready() -> (Rc<Log>, Trial, Instant) {
    let log = Rc::new(Log::default());
    let mut trial = Session::Waiting(Device(log.clone()));
    let now = Instant::now();
    log.active.set(true);
    log.cursor.set(Some((31, 42)));
    trial.arm(HD, false, || Some(log.clone()), now);
    (log, trial, now)
}

#[test]
fn desktop_requires_an_explicit_host_setting() {
    for mode in [
        None,
        Some(""),
        Some("1"),
        Some("yes"),
        Some("Desktop"),
        Some("desktop "),
    ] {
        assert_eq!(configured(mode), Mode::SendInput);
    }
    assert_eq!(configured(Some("desktop")), Mode::Desktop);
    assert_eq!(configured(Some("lab")), Mode::Lab);
}

fn desktop() -> (Rc<Log>, Router<Device>, Instant) {
    desktop_with_driver(false)
}

fn desktop_with_driver(relative: bool) -> (Rc<Log>, Router<Device>, Instant) {
    let log = Rc::new(Log::default());
    let now = Instant::now();
    (log.clone(), Router::new(Device(log), relative, now), now)
}

fn by(dx: f32, dy: f32) -> Event {
    Event::PointerBy { dx, dy }
}

fn left(down: bool) -> Event {
    Event::Button {
        button: Button::Left,
        down,
    }
}

#[test]
fn game_capture_selects_the_relative_collection_before_the_first_click() {
    let (log, mut router, now) = desktop_with_driver(true);
    assert_eq!(router.send(&MOVE, Some(HD), now), Route::Report(1));
    assert_eq!(router.send(&by(0., 0.), None, now), Route::Ignore);
    let edges = [
        Button::Left,
        Button::Right,
        Button::Middle,
        Button::Back,
        Button::Forward,
    ];
    for (i, button) in edges.into_iter().enumerate() {
        let press = Event::Button { button, down: true };
        assert_eq!(router.send(&press, Some(HD), now), Route::Report(4));
        assert_eq!(router.send(&press, Some(HD), now), Route::Ignore);
        assert_eq!(
            log.reports.borrow()[i + 1],
            [4, (2 << i) - 1, 0, 0, 0, 0, 0, 0, 0]
        );
    }
    assert_eq!(
        router.send(&by(-32767., 32767.), None, now),
        Route::Report(4)
    );
    assert_eq!(log.reports.borrow()[6], [4, 31, 1, 128, 255, 127, 0, 0, 0]);
    assert!(router.maintain(true, now + Duration::from_millis(501)));
    assert_eq!(log.beats.get(), 1);
    for button in edges.into_iter().rev() {
        assert_eq!(
            router.send(
                &Event::Button {
                    button,
                    down: false
                },
                None,
                now
            ),
            Route::Report(4)
        );
    }
    assert_eq!(
        log.reports.borrow().last(),
        Some(&[4, 0, 0, 0, 0, 0, 0, 0, 0])
    );
    assert!(router.maintain(false, now + Duration::from_secs(3)));
}

#[test]
fn game_motion_preserves_fractional_counts_without_wrap_or_overshoot() {
    let (log, mut router, now) = desktop_with_driver(true);
    let mut sent = (0, 0);
    let mut requested = (0., 0.);
    for (dx, dy) in [(0.25, -0.5), (1.75, -3.25), (-0.5, 0.125), (-1.5, 3.625)] {
        for _ in 0..250 {
            requested.0 += dx;
            requested.1 += dy;
            match router.send(&by(dx, dy), None, now) {
                Route::Ignore => {}
                Route::Report(4) => {
                    let [4, 0, xl, xh, yl, yh, 0, 0, 0] = *log.reports.borrow().last().unwrap()
                    else {
                        panic!()
                    };
                    sent.0 += i32::from(i16::from_le_bytes([xl, xh]));
                    sent.1 += i32::from(i16::from_le_bytes([yl, yh]));
                }
                route => panic!("unexpected route {route:?}"),
            }
            assert!((requested.0 - sent.0 as f32).abs() < 1.);
            assert!((requested.1 - sent.1 as f32).abs() < 1.);
        }
    }
    assert_eq!(sent, (0, 0));
    let before = log.reports.borrow().len();
    assert_eq!(router.send(&by(-0.75, 0.25), None, now), Route::Ignore);
    for bad in [f32::NAN, f32::INFINITY, -f32::INFINITY, -65536., 65536.] {
        assert_eq!(router.send(&by(bad, 1.), None, now), Route::Refuse);
        assert_eq!(router.send(&by(-1., bad), None, now), Route::Refuse);
    }
    assert_eq!(log.reports.borrow().len(), before);
    assert_eq!(router.send(&by(-0.25, 0.75), None, now), Route::Report(4));
    assert_eq!(
        log.reports.borrow()[before],
        [4, 0, 255, 255, 1, 0, 0, 0, 0]
    );
}

#[test]
fn game_wheel_uses_the_held_mask_but_never_repeats_a_delta() {
    let (log, mut router, now) = desktop_with_driver(true);
    let wheel = |dy| Event::Scroll { dx: 0., dy };
    assert_eq!(router.send(&by(3., -4.), None, now), Route::Report(4));
    assert_eq!(router.send(&left(true), Some(HD), now), Route::Report(4));
    assert_eq!(router.send(&wheel(12.5), None, now), Route::Ignore);
    assert_eq!(router.send(&wheel(6400.), None, now), Route::Refuse);
    assert_eq!(router.send(&wheel(37.5), None, now), Route::Report(4));
    assert_eq!(router.send(&wheel(-6350.), None, now), Route::Report(4));
    assert_eq!(
        router.send(&Event::Scroll { dx: 1., dy: -1. }, None, now),
        Route::Native
    );
    assert_eq!(router.send(&left(false), None, now), Route::Report(4));
    assert_eq!(
        *log.reports.borrow(),
        [
            [4, 0, 3, 0, 252, 255, 0, 0, 0],
            [4, 1, 0, 0, 0, 0, 0, 0, 0],
            [4, 1, 0, 0, 0, 0, 255, 0, 0],
            [4, 1, 0, 0, 0, 0, 127, 0, 0],
            [4, 0, 0, 0, 0, 0, 0, 0, 0],
        ]
    );
}

#[test]
fn switching_capture_mid_drag_releases_only_the_original_mouse() {
    let (log, mut router, now) = desktop_with_driver(true);
    let up = Event::ButtonAt {
        x: 0.,
        y: 1.,
        button: Button::Left,
        down: false,
    };
    for (event, id) in [
        (DOWN, 1),
        (by(2., -1.), 4),
        (left(false), 3),
        (left(true), 4),
        (MOVE, 1),
        (up, 4),
        (DOWN, 1),
    ] {
        assert_eq!(router.send(&event, Some(HD), now), Route::Report(id));
    }
    assert_eq!(
        *log.reports.borrow(),
        [
            HD.absolute((480, 540), 1),
            [4, 0, 2, 0, 255, 255, 0, 0, 0],
            [3, 0, 0, 0, 0, 0, 0, 0, 0],
            [4, 1, 0, 0, 0, 0, 0, 0, 0],
            HD.absolute((1440, 270), 0),
            [4, 0, 0, 0, 0, 0, 0, 0, 0],
            HD.absolute((480, 540), 1),
        ]
    );
}

#[test]
fn recapture_and_display_changes_discard_fractional_input() {
    for boundary in [MOVE, Event::Display(1), by(0., 0.)] {
        let (log, mut router, now) = desktop_with_driver(true);
        let half = by(0.5, -0.5);
        let scroll = Event::Scroll { dx: 0., dy: -25. };
        for e in [&half, &scroll] {
            assert_eq!(router.send(e, None, now), Route::Ignore);
        }
        router.send(&boundary, Some(HD), now);
        if matches!(boundary, Event::Display(1)) {
            assert_eq!(router.send(&Event::Display(0), Some(HD), now), Route::Native);
        }
        for e in [&half, &scroll] {
            assert_eq!(router.send(e, None, now), Route::Ignore);
        }
        assert_eq!(router.send(&left(true), Some(HD), now), Route::Report(4));
        assert_eq!(router.send(&Event::Display(1), None, now), Route::Native);
        assert_eq!(router.send(&left(false), None, now), Route::Report(4));
        assert_eq!(
            log.reports.borrow().last(),
            Some(&[4, 0, 0, 0, 0, 0, 0, 0, 0])
        );
    }
}

#[test]
fn redundant_display_zero_preserves_pointer_mode_and_scroll_remainder() {
    // Absolute v4 pointer + fractional abs_scroll must survive redundant Event::Display(0).
    let (log, mut router, now) = desktop_v4();
    assert_eq!(router.send(&MOVE, Some(HD), now), Route::Report(1));
    assert_eq!(
        router.send(&Event::Scroll { dx: 25., dy: -25. }, None, now),
        Route::Ignore
    );
    assert_eq!(router.send(&Event::Display(0), Some(HD), now), Route::Native);
    // Second half of the scroll completes on HID Report 3 (did NOT reset to Native or wipe abs_scroll).
    assert_eq!(
        router.send(&Event::Scroll { dx: 25., dy: -25. }, None, now),
        Route::Report(3)
    );
    assert_eq!(
        log.reports.borrow().last(),
        Some(&[3, 0, 0, 0, 0, 0, 1, 1, 0])
    );

    // Relative pointer + fractional motion also survives redundant Event::Display(0).
    assert_eq!(router.send(&by(0.5, -0.5), None, now), Route::Ignore);
    assert_eq!(router.send(&Event::Display(0), Some(HD), now), Route::Native);
    assert_eq!(router.send(&by(0.5, -0.5), None, now), Route::Report(4));
    assert_eq!(
        log.reports.borrow().last(),
        Some(&[4, 0, 1, 0, 255, 255, 0, 0, 0])
    );

    // Switching away to display 1 and back to display 0 still resets pointer state.
    assert_eq!(router.send(&Event::Display(1), None, now), Route::Native);
    assert_eq!(router.send(&Event::Display(0), Some(HD), now), Route::Native);
    assert_eq!(
        router.send(&Event::Scroll { dx: 25., dy: -25. }, None, now),
        Route::Native
    );
}

#[test]
fn recapture_clears_native_fractions_on_v2_and_during_a_native_drag_on_v3() {
    for v3 in [false, true] {
        let (log, mut router, now) = desktop_with_driver(v3);
        if v3 {
            assert_eq!(router.send(&DOWN, None, now), Route::Native);
            router.native_button(Button::Left, true);
        }
        let mut remainder = (0., 0.);
        for (dx, dy, expected) in [
            (0.5, -0.5, (0, 0)),
            (0., 0., (0, 0)),
            (0.5, -0.5, (0, 0)),
            (0.5, 0., (1, 0)),
            (0., -0.5, (0, -1)),
        ] {
            assert_eq!(router.send(&by(dx, dy), Some(HD), now), Route::Native);
            assert_eq!(coordinates::relative(&mut remainder, dx, dy), expected);
        }
        assert!(log.reports.borrow().is_empty());
    }
}

#[test]
fn game_reports_respect_timeouts_and_ambiguous_io_never_asks_for_native_replay() {
    for expire in [true, false] {
        let (log, mut router, now) = desktop_with_driver(true);
        assert_eq!(router.send(&by(0., 0.), None, now), Route::Ignore);
        assert_eq!(router.send(&left(true), Some(HD), now), Route::Report(4));
        log.broken.set(!expire);
        let stamp = if expire {
            now + Duration::from_secs(2)
        } else {
            now
        };
        assert_eq!(router.send(&by(1., -1.), None, stamp), Route::Failed);
        assert_eq!(log.reports.borrow().len(), if expire { 1 } else { 2 });
        drop(router);
        assert_eq!(log.drops.get(), 1);
    }
}

#[test]
fn desktop_presses_and_releases_at_the_wire_pixel() {
    let (log, mut router, now) = desktop();
    let up = Event::ButtonAt {
        button: Button::Left,
        down: false,
        x: 0.75,
        y: 0.25,
    };
    for (event, id) in [
        (
            Event::Key {
                usage: SHIFT,
                down: true,
            },
            2,
        ),
        (DOWN, 1),
        (MOVE, 1),
        (up, 1),
        (
            Event::Key {
                usage: SHIFT,
                down: false,
            },
            2,
        ),
    ] {
        assert_eq!(router.send(&event, Some(HD), now), Route::Report(id));
    }
    assert_eq!(
        *log.reports.borrow(),
        [
            [2, 2, 0, 0, 0, 0, 0, 0, 0],
            HD.absolute((480, 540), 1),
            HD.absolute((1440, 270), 1),
            HD.absolute((1440, 270), 0),
            [2, 0, 0, 0, 0, 0, 0, 0, 0]
        ]
    );
    assert!(router.maintain(false, now + Duration::from_secs(5)));
}

#[test]
fn desktop_missing_display_rejects_new_presses_but_keeps_release_on_its_owner() {
    let press = Event::Button {
        button: Button::Left,
        down: true,
    };
    let touch = |phase| Event::Touch {
        slot: 1,
        x: 0.5,
        y: 0.5,
        phase,
    };
    for event in [
        MOVE,
        DOWN,
        press,
        touch(TouchPhase::Down),
        touch(TouchPhase::Move),
        Event::PointerBy { dx: -1., dy: 1. },
        Event::Scroll { dx: 0., dy: 1. },
    ] {
        assert!(needs_display(&event));
    }
    let up = Event::ButtonAt {
        x: 0.75,
        y: 0.25,
        button: Button::Left,
        down: false,
    };
    assert!(!needs_display(&up));
    assert!(!needs_display(&touch(TouchPhase::Up)));
    assert!(!needs_display(&Event::Display(0)));
    assert!(!needs_display(&Event::Button {
        button: Button::Left,
        down: false
    }));
    let (log, mut router, now) = desktop();
    assert_eq!(router.send(&DOWN, Some(HD), now), Route::Report(1));
    assert_eq!(router.send(&Event::Display(1), None, now), Route::Native);
    assert_eq!(router.send(&up, None, now), Route::Report(3));
    assert_eq!(router.send(&up, Some(HD), now), Route::Ignore);
    assert_eq!(
        *log.reports.borrow(),
        [HD.absolute((480, 540), 1), [3, 0, 0, 0, 0, 0, 0, 0, 0]]
    );
}

#[test]
fn desktop_chords_do_not_migrate_between_devices() {
    let (log, mut router, now) = desktop();
    let press = Event::Button {
        button: Button::Left,
        down: true,
    };
    let up = Event::Button {
        button: Button::Left,
        down: false,
    };
    let rel = Event::PointerBy { dx: -0.5, dy: 1.0 };
    for e in [&rel, &press, &MOVE, &up] {
        assert_eq!(router.send(e, Some(HD), now), Route::Native);
    }
    assert!(log.reports.borrow().is_empty());
    assert_eq!(router.send(&MOVE, Some(HD), now), Route::Report(1));
    assert_eq!(router.send(&press, Some(HD), now), Route::Report(3));
    assert_eq!(router.send(&rel, Some(HD), now), Route::Native);
    assert_eq!(router.send(&up, None, now), Route::Report(3));
    assert_eq!(router.send(&up, Some(HD), now), Route::Ignore);
    assert_eq!(
        log.reports.borrow().last(),
        Some(&[3, 0, 0, 0, 0, 0, 0, 0, 0])
    );
    assert_eq!(router.send(&DOWN, None, now), Route::Native);
    assert_eq!(router.send(&up, Some(HD), now), Route::Native);
    assert_eq!(router.send(&DOWN, Some(HD), now), Route::Report(1));
    assert_eq!(router.send(&Event::Display(1), None, now), Route::Native);
    assert_eq!(router.send(&up, None, now), Route::Report(3));
}

#[test]
fn relative_release_does_not_invent_an_absolute_move() {
    let (_, mut router, now) = desktop_with_driver(true);
    let up = Event::ButtonAt {
        x: 0.75,
        y: 0.25,
        button: Button::Left,
        down: false,
    };
    assert_eq!(router.send(&by(2., -1.), None, now), Route::Report(4));
    for event in [left(true), up, left(true), left(false)] {
        assert_eq!(router.send(&event, Some(HD), now), Route::Report(4));
    }
    assert_eq!(router.send(&DOWN, Some(HD), now), Route::Report(1));
}

#[test]
fn native_release_never_confirms_an_absolute_hid_target() {
    let up = Event::ButtonAt {
        x: 0.75,
        y: 0.25,
        button: Button::Left,
        down: false,
    };
    for retry_accepted in [true, false] {
        let (log, mut router, now) = desktop_with_driver(true);
        assert_eq!(router.send(&DOWN, None, now), Route::Native);
        router.native_button(Button::Left, true);
        // The original screen returns, but SendInput rejects the array.
        assert_eq!(router.send(&up, Some(HD), now), Route::Native);
        router.native_button(Button::Left, !retry_accepted);
        if retry_accepted {
            // The injector guards the unconfirmed pixel and rejects this
            // stationary press. No false hold can survive that refusal.
            assert_eq!(router.send(&left(true), Some(HD), now), Route::Native);
            router.native_button(Button::Left, false);
        } else {
            // Neither attempt released the native button. Preserve its
            // owner across relative motion and a subsequent plain up.
            assert_eq!(router.send(&by(2., 1.), Some(HD), now), Route::Native);
            assert_eq!(router.send(&left(false), Some(HD), now), Route::Native);
            router.native_button(Button::Left, false);
        }
        assert!(log.reports.borrow().is_empty());
        assert_eq!(router.send(&by(1., 0.), Some(HD), now), Route::Report(4));
        assert_eq!(router.send(&left(true), Some(HD), now), Route::Report(4));
    }
}

#[test]
fn desktop_keyboard_overflow_repeats_and_native_events() {
    let (log, mut router, now) = desktop();
    let mut key = |usage, down| router.send(&Event::Key { usage, down }, None, now);
    for usage in 4..10 {
        assert_eq!(key(usage, true), Route::Report(2));
    }
    assert_eq!(key(4, true), Route::Ignore);
    assert_eq!(key(10, true), Route::Native);
    assert_eq!(key(4, false), Route::Report(2));
    assert_eq!(key(10, false), Route::Native);
    assert_eq!(key(0x7f, true), Route::Native);
    assert_eq!(key(0x7f, false), Route::Native);
    for usage in 5..10 {
        assert_eq!(key(usage, false), Route::Report(2));
    }
    assert_eq!(key(0xe0, true), Route::Report(2));
    assert_eq!(key(0xe2, true), Route::Report(2));
    assert_eq!(key(0x4c, true), Route::Refuse);
    assert_eq!(key(0x4c, false), Route::Ignore);
    assert_eq!(key(0xe2, false), Route::Report(2));
    assert_eq!(key(0xe0, false), Route::Report(2));
    assert_eq!(
        log.reports.borrow().last(),
        Some(&[2, 0, 0, 0, 0, 0, 0, 0, 0])
    );
    for event in [Event::Scroll { dx: 0.2, dy: -2.0 }, Event::Text("Ä".into())] {
        assert_eq!(router.send(&event, Some(HD), now), Route::Native);
    }
}

#[test]
fn desktop_ambiguous_io_and_stale_holds_never_request_native_replay() {
    let (log, mut router, now) = desktop();
    assert_eq!(router.send(&DOWN, Some(HD), now), Route::Report(1));
    assert!(router.maintain(true, now + Duration::from_millis(500)));
    assert_eq!(log.beats.get(), 1);
    assert!(!router.maintain(false, now + Duration::from_millis(501)));
    assert_eq!(
        router.send(&MOVE, Some(HD), now + Duration::from_millis(2500)),
        Route::Failed
    );
    assert_eq!(log.reports.borrow().len(), 1);
    let (log, mut router, now) = desktop();
    log.broken.set(true);
    assert_eq!(router.send(&DOWN, Some(HD), now), Route::Failed);
    assert_eq!(log.reports.borrow().len(), 1);
}

#[test]
fn no_input_before_local_claim_and_no_rearming() {
    let log = Rc::new(Log::default());
    let mut trial = Session::Waiting(Device(log.clone()));
    let now = Instant::now();
    trial.arm(HD, false, || None, now);
    trial.arm(HD, false, || Some(log.clone()), now);
    assert_eq!(trial.send(&DOWN, HD, now), Delivery::Refused);
    assert!(log.reports.borrow().is_empty());
    log.active.set(true);
    trial.arm(
        HD,
        true,
        || panic!("wait for the pre-grant hold to end"),
        now,
    );
    trial.arm(HD, false, || Some(log.clone()), now);
    assert_eq!(trial.send(&DOWN, HD, now), Delivery::Accepted);
    log.active.set(false);
    assert!(!trial.maintain(HD, true, now));
    log.active.set(true);
    trial.arm(HD, false, || panic!("a lost claim is terminal"), now);
    assert_eq!(trial.send(&MOVE, HD, now), Delivery::Refused);
    assert_eq!(log.reports.borrow().len(), 1);
    assert_eq!(log.drops.get(), 1);
}

#[test]
fn ordered_shift_click_drag_release_in_one_report_per_edge() {
    let (log, mut trial, now) = ready();
    for event in [
        Event::Key {
            usage: SHIFT,
            down: true,
        },
        DOWN,
        MOVE,
        Event::ButtonAt {
            x: 0.75,
            y: 0.25,
            button: Button::Left,
            down: false,
        },
        Event::Key {
            usage: SHIFT,
            down: false,
        },
    ] {
        assert_eq!(trial.send(&event, HD, now), Delivery::Accepted);
    }
    assert_eq!(
        *log.reports.borrow(),
        [
            [2, 2, 0, 0, 0, 0, 0, 0, 0],
            HD.absolute((480, 540), 1),
            HD.absolute((1440, 270), 1),
            HD.absolute((1440, 270), 0),
            [2, 0, 0, 0, 0, 0, 0, 0, 0],
        ]
    );
    assert!(trial.maintain(HD, false, now + Duration::from_secs(3)));
    assert_eq!(log.beats.get(), 0);
}

#[test]
fn every_desktop_pixel_round_trips_in_the_lab_model() {
    for size in [
        1u32, 2, 3, 640, 1080, 1198, 1920, 2232, 3840, 7680, 8192, 16383, 16384,
    ] {
        let screen = Screen(size, size);
        for p in 0..size {
            let at = (p as f32 + 0.5) / size as f32;
            let pixel = screen.point(at, at).unwrap();
            assert_eq!(pixel, (p as i32, p as i32));
            let report = screen.absolute(pixel, 0);
            assert_eq!(report[6..], [0, 0, 0]);
            for bytes in [&report[2..4], &report[4..6]] {
                let code = u16::from_le_bytes(bytes.try_into().unwrap()) as u32;
                assert_eq!(code * size / 32768, p);
            }
        }
    }
    assert_eq!(HD.point(1., 0.), Some((1919, 0)));
    for x in [f32::NAN, f32::INFINITY, -0.1, 1.01] {
        assert_eq!(HD.point(x, 0.), None);
    }
    assert!(!Screen(16385, 1).supported());
    assert!(!Screen(10, 0).supported());
}

#[test]
fn five_buttons_and_release_never_replay_the_old_position() {
    let (log, mut trial, now) = ready();
    assert_eq!(trial.send(&DOWN, HD, now), Delivery::Accepted);
    assert_eq!(trial.send(&DOWN, HD, now), Delivery::Refused);
    log.cursor.set(Some((480, 540)));
    for button in [Button::Right, Button::Middle, Button::Back, Button::Forward] {
        let event = Event::Button { button, down: true };
        assert_eq!(trial.send(&event, HD, now), Delivery::Accepted);
        assert_eq!(trial.send(&event, HD, now), Delivery::Skipped);
    }
    log.cursor.set(Some((999, 512)));
    let up = Event::Button {
        button: Button::Left,
        down: false,
    };
    assert_eq!(trial.send(&up, HD, now), Delivery::Accepted);
    let reports = log.reports.borrow();
    assert_eq!(reports.len(), 6);
    assert_eq!(reports[4], [3, 31, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(reports[5], [3, 30, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn no_key_eviction_truncation_or_duplicate_down() {
    let mut held = Held::default();
    let mut supported = 0;
    for usage in 0..=u16::MAX {
        if let Some(report) = held.keyboard(usage, true) {
            assert_eq!(report[0], 2);
            assert!(held.keyboard(usage, true).is_none());
            assert_eq!(
                held.keyboard(usage, false),
                Some([2, 0, 0, 0, 0, 0, 0, 0, 0])
            );
            supported += 1;
        }
    }
    assert_eq!(supported, 118 + 8);
    for key in 4..10 {
        held.keyboard(key, true).unwrap();
    }
    assert!(held.keyboard(10, true).is_none());
    assert!(held.keyboard(0x104, false).is_none());
    assert_eq!(
        held.keyboard(SHIFT, true),
        Some([2, 2, 0, 4, 5, 6, 7, 8, 9])
    );
    held.keyboard(6, false).unwrap();
    assert_eq!(held.keyboard(10, true), Some([2, 2, 0, 4, 5, 10, 7, 8, 9]));
}

#[test]
fn watchdog_renews_only_held_and_authorized_input() {
    let (log, mut trial, now) = ready();
    assert!(trial.maintain(HD, false, now + Duration::from_secs(3)));
    let now = now + Duration::from_secs(4);
    assert_eq!(trial.send(&DOWN, HD, now), Delivery::Accepted);
    assert!(trial.maintain(HD, true, now + Duration::from_millis(499)));
    assert_eq!(log.beats.get(), 0);
    for n in 1..=6 {
        assert!(trial.maintain(HD, true, now + Duration::from_millis(500 * n)));
    }
    assert_eq!(log.beats.get(), 6);
    assert!(!trial.maintain(HD, false, now + Duration::from_millis(3001)));
    assert_eq!(log.drops.get(), 1);
    assert_eq!(log.beats.get(), 6);
}

#[test]
fn stale_input_or_heartbeat_cannot_revive_an_expired_writer() {
    for late_report in [true, false] {
        let (log, mut trial, now) = ready();
        assert_eq!(trial.send(&DOWN, HD, now), Delivery::Accepted);
        let deadline = now + Duration::from_secs(2);
        if late_report {
            assert_eq!(trial.send(&MOVE, HD, deadline), Delivery::Abort);
        } else {
            assert!(!trial.maintain(HD, true, deadline));
        }
        assert_eq!(log.reports.borrow().len(), 1);
        assert_eq!(log.beats.get(), 0);
        assert_eq!(log.drops.get(), 1);
    }
}

#[test]
fn io_failure_is_terminal_even_if_the_driver_might_have_accepted_a_report() {
    for on_write in [true, false] {
        let (log, mut trial, now) = ready();
        log.broken.set(on_write);
        let result = trial.send(&DOWN, HD, now);
        if on_write {
            assert_eq!(result, Delivery::Abort);
        } else {
            assert_eq!(result, Delivery::Accepted);
            log.broken.set(true);
            assert!(!trial.maintain(HD, true, now + Duration::from_secs(1)));
        }
        log.broken.set(false);
        assert_eq!(trial.send(&DOWN, HD, now), Delivery::Refused);
        assert_eq!(log.reports.borrow().len(), 1);
        assert_eq!(log.drops.get(), 1);
    }
}

#[test]
fn changing_display_losing_focus_or_covering_the_target_closes_the_writer() {
    for (event, screen, focus, covered) in [
        (Event::Display(1), HD, true, None),
        (DOWN, Screen(1280, 720), true, None),
        (Event::PointerBy { dx: 1., dy: -1. }, HD, true, None),
        (Event::PointerTo { x: 0., y: f32::NAN }, HD, true, None),
        (DOWN, HD, false, None),
        (DOWN, HD, true, Some((480, 540))),
        (
            Event::Button {
                button: Button::Left,
                down: true,
            },
            HD,
            true,
            Some((31, 42)),
        ),
    ] {
        let (log, mut trial, now) = ready();
        log.active.set(focus);
        log.blocked.set(covered);
        assert_eq!(trial.send(&event, screen, now), Delivery::Abort);
        assert_eq!(trial.send(&DOWN, HD, now), Delivery::Refused);
        assert!(log.reports.borrow().is_empty());
        assert_eq!(log.drops.get(), 1);
    }
}

#[test]
fn fifty_unit_scroll_deltas_make_exactly_one_step_in_either_direction() {
    let (log, mut trial, now) = ready();
    for dy in [-1., 1.] {
        for i in 1..=50 {
            assert_eq!(
                trial.send(&Event::Scroll { dx: 0., dy }, HD, now),
                if i < 50 {
                    Delivery::Skipped
                } else {
                    Delivery::Accepted
                }
            );
        }
    }
    assert_eq!(
        *log.reports.borrow(),
        [[3, 0, 0, 0, 0, 0, 1, 0, 0], [3, 0, 0, 0, 0, 0, 255, 0, 0]]
    );
}

#[test]
fn fractional_vertical_scroll_has_zero_deltas_and_keeps_the_button_mask() {
    let (log, mut trial, now) = ready();
    trial.send(&DOWN, HD, now);
    let half = Event::Scroll { dx: 0., dy: -25. };
    assert_eq!(trial.send(&half, HD, now), Delivery::Skipped);
    for (dx, dy) in [(1., 0.), (0., f32::NAN), (0., -10000.)] {
        assert_eq!(
            trial.send(&Event::Scroll { dx, dy }, HD, now),
            Delivery::Refused
        );
    }
    assert_eq!(trial.send(&half, HD, now), Delivery::Accepted);
    assert_eq!(log.reports.borrow()[1], [3, 1, 0, 0, 0, 0, 1, 0, 0]);
    log.cursor.set(None);
    assert_eq!(
        trial.send(&Event::Scroll { dx: 0., dy: 50. }, HD, now),
        Delivery::Accepted
    );
    assert_eq!(log.reports.borrow()[2], [3, 1, 0, 0, 0, 0, 255, 0, 0]);
}

#[test]
fn pre_grant_display_controls_and_stale_chords_never_cross_the_claim() {
    let (log, mut trial, now) = ready();
    assert_eq!(
        trial.queued(&MOVE, HD, now, Some(99), 100),
        Delivery::Refused
    );
    let down = Event::Button {
        button: Button::Left,
        down: true,
    };
    assert_eq!(
        trial.queued(&down, HD, now, Some(101), 100),
        Delivery::Abort
    );
    assert!(log.reports.borrow().is_empty());
    for stamp in [None, Some(0), Some(99), Some(100)] {
        let (log, mut trial, now) = ready();
        let shift = Event::Key {
            usage: SHIFT,
            down: true,
        };
        assert_eq!(trial.queued(&shift, HD, now, stamp, 100), Delivery::Abort);
        assert_eq!(
            trial.queued(&DOWN, HD, now, Some(110), 100),
            Delivery::Refused
        );
        assert!(log.reports.borrow().is_empty());
    }
    let mut trial = Session::Waiting(Device(log.clone()));
    assert_eq!(
        trial.queued(&Event::Display(1), HD, now, None, 0),
        Delivery::Abort
    );
    trial.arm(HD, false, || Some(log.clone()), now);
    assert_eq!(
        trial.queued(&DOWN, HD, now, Some(101), 100),
        Delivery::Refused
    );
    let (_, mut trial, now) = ready();
    assert_eq!(
        trial.queued(&DOWN, HD, now, Some(101), 100),
        Delivery::Accepted
    );
}

#[test]
fn lab_does_not_send_system_shortcuts_or_media_controls() {
    for usage in [0x7f, 0x80, 0x81, 0xe0, 0xe2, 0xe3, 0xe4, 0xe6, 0xe7, 0x4c] {
        let (log, mut trial, now) = ready();
        assert_eq!(
            trial.send(&Event::Key { usage, down: true }, HD, now),
            Delivery::Abort
        );
        assert!(log.reports.borrow().is_empty());
    }
    let (log, mut trial, now) = ready();
    for usage in [0x04, 0x1d, 0x27, 0xe1, 0xe5] {
        for down in [true, false] {
            assert_eq!(
                trial.send(&Event::Key { usage, down }, HD, now),
                Delivery::Accepted
            );
        }
    }
    assert_eq!(log.reports.borrow().len(), 10);
}

fn desktop_v4() -> (Rc<Log>, Router<Device>, Instant) {
    let log = Rc::new(Log::default());
    let now = Instant::now();
    (
        log.clone(),
        Router::with_version(Device(log), Protocol::V4, now),
        now,
    )
}

#[test]
fn v4_nkro_supports_more_than_six_keys_extended_keys_and_blocks_cad() {
    let (log, mut router, now) = desktop_v4();
    // Hold 8 ordinary keys plus Apple Keypad '=' (0x67) and JIS LANG2 (0x91) simultaneously.
    let keys = [0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x67, 0x91];
    for &usage in &keys {
        assert_eq!(
            router.send(&Event::Key { usage, down: true }, None, now),
            Route::Report(2)
        );
    }
    assert_eq!(log.nkro_reports.borrow().len(), keys.len());
    let last = *log.nkro_reports.borrow().last().unwrap();
    assert_eq!(last[0], 2);
    assert_eq!(last[1], 0);
    for &usage in &keys {
        let u = usage as usize;
        assert_ne!(last[2 + (u >> 3)] & (1 << (u & 7)), 0);
    }
    // Redundant down is ignored (typematic repeat owned by Windows).
    assert_eq!(
        router.send(&Event::Key { usage: 0x67, down: true }, None, now),
        Route::Ignore
    );
    // Ctrl+Alt+Del must still be refused in NKRO mode.
    assert_eq!(
        router.send(&Event::Key { usage: 0xe0, down: true }, None, now),
        Route::Report(2)
    );
    assert_eq!(
        router.send(&Event::Key { usage: 0xe2, down: true }, None, now),
        Route::Report(2)
    );
    assert_eq!(
        router.send(&Event::Key { usage: 0x4c, down: true }, None, now),
        Route::Refuse
    );
    // Heartbeat fires while NKRO keys are held.
    assert!(router.maintain(true, now + Duration::from_millis(501)));
    assert_eq!(log.beats.get(), 1);
    // Release everything -> idle.
    for &usage in keys.iter().chain(&[0xe0, 0xe2]) {
        assert_eq!(
            router.send(&Event::Key { usage, down: false }, None, now),
            Route::Report(2)
        );
    }
    assert_eq!(log.nkro_reports.borrow().last().unwrap()[1..], [0u8; 20]);
    assert!(router.maintain(false, now + Duration::from_secs(3)));
}

#[test]
fn v4_consumer_control_routes_volume_and_renews_lease() {
    let (log, mut router, now) = desktop_v4();
    assert_eq!(
        router.send(&Event::Key { usage: 0x7f, down: true }, None, now),
        Route::Report(5)
    );
    assert_eq!(
        router.send(&Event::Key { usage: 0x80, down: true }, None, now),
        Route::Report(5)
    );
    assert_eq!(
        router.send(&Event::Key { usage: 0x80, down: true }, None, now),
        Route::Ignore
    );
    assert!(router.maintain(true, now + Duration::from_millis(501)));
    assert_eq!(log.beats.get(), 1);
    assert_eq!(
        router.send(&Event::Key { usage: 0x7f, down: false }, None, now),
        Route::Report(5)
    );
    assert_eq!(
        router.send(&Event::Key { usage: 0x80, down: false }, None, now),
        Route::Report(5)
    );
    assert_eq!(
        *log.reports.borrow(),
        [
            [5, 0x01, 0, 0, 0, 0, 0, 0, 0],
            [5, 0x03, 0, 0, 0, 0, 0, 0, 0],
            [5, 0x02, 0, 0, 0, 0, 0, 0, 0],
            [5, 0x00, 0, 0, 0, 0, 0, 0, 0],
        ]
    );
    assert!(router.maintain(false, now + Duration::from_secs(3)));
}

#[test]
fn v4_horizontal_and_diagonal_scroll_use_ac_pan_on_both_mice() {
    let (log, mut router, now) = desktop_v4();
    // Absolute mode: diagonal scroll uses Report ID 3 (vertical byte 6, AC Pan byte 7).
    assert_eq!(router.send(&MOVE, Some(HD), now), Route::Report(1));
    assert_eq!(
        router.send(&Event::Scroll { dx: 25., dy: -25. }, None, now),
        Route::Ignore
    );
    assert_eq!(
        router.send(&Event::Scroll { dx: 25., dy: -25. }, None, now),
        Route::Report(3)
    );
    assert_eq!(
        log.reports.borrow().last(),
        Some(&[3, 0, 0, 0, 0, 0, 1, 1, 0])
    );

    // Relative mode: diagonal scroll uses Report ID 4 (vertical byte 6, AC Pan byte 7).
    assert_eq!(router.send(&by(0., 0.), None, now), Route::Ignore);
    assert_eq!(router.send(&left(true), None, now), Route::Report(4));
    assert_eq!(
        router.send(&Event::Scroll { dx: -100., dy: 50. }, None, now),
        Route::Report(4)
    );
    assert_eq!(
        log.reports.borrow().last(),
        Some(&[4, 1, 0, 0, 0, 0, 255, 254, 0])
    );
    assert_eq!(router.send(&left(false), None, now), Route::Report(4));
}
