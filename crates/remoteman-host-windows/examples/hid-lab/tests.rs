use super::Step::*;
use super::*;

const MODES: [Mode; 4] = [Mode::Separate, Mode::Array, Mode::Combined, Mode::Hid];
const SCREEN: Screen = Screen {
    size: Pixel(1024, 1024),
    origin: Pixel(0, 0),
};

fn trial(mode: Mode) -> Trace {
    Trace::new(Run {
        mode,
        number: 1,
        total: 1,
    })
}

fn call(step: Step) -> Call {
    let submit = 1000 + 100 * step as i64;
    Call {
        submit,
        returned: submit + 2,
        complete: submit + 2,
    }
}

fn message(step: Step, at: i64) -> Message {
    Message {
        step,
        at,
        dispatch: at + 1,
        pixel: step.pixel(),
        shift: step != ShiftUp,
        left: matches!(step, Press | Drag),
        repeat: false,
    }
}

fn event(step: Step) -> Message {
    message(step, call(step).submit + 10)
}

fn through(mode: Mode, last: Step) -> Trace {
    let mut trace = trial(mode);
    for &step in mode.calls() {
        trace.submit(step, call(step)).unwrap();
        trace.observe(event(step)).unwrap();
        if step == last {
            break;
        }
    }
    trace
}

fn output(trace: &Trace) -> String {
    let mut bytes = vec![];
    trace.write(&mut bytes, 10_000_000, SCREEN, None).unwrap();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn only_explicit_bounded_abba_has_multiple_trials() {
    let schedule = |args: &[&str]| Run::schedule(args.iter().map(OsString::from));
    for (name, mode) in ["separate", "array", "combined", "hid"]
        .into_iter()
        .zip(MODES)
    {
        assert_eq!(
            schedule(&[name]).unwrap(),
            vec![Run {
                mode,
                number: 1,
                total: 1
            }]
        );
        assert!(!schedule(&[name]).unwrap()[0].needs_hid_probe());
        assert!(schedule(&[name, "1"]).is_none());
    }
    let block = [Mode::Array, Mode::Hid, Mode::Hid, Mode::Array];
    assert_eq!(schedule(&["abba"]), schedule(&["abba", "1"]));
    for blocks in 1..=3 {
        let runs = schedule(&["abba", &blocks.to_string()]).unwrap();
        assert_eq!(runs.len(), 4 * blocks);
        for (i, run) in runs.into_iter().enumerate() {
            assert_eq!(run.needs_hid_probe(), i == 0);
            assert_eq!(run.mode, block[i % 4]);
            assert_eq!((run.number, run.total), (i + 1, 4 * blocks));
            let trace = Trace::new(run);
            assert!(output(&trace).lines().next().unwrap().ends_with(&format!(
                ",trial={},trials={}",
                i + 1,
                4 * blocks
            )));
            assert!(!trace.received(ShiftDown));
        }
    }
    for bad in [
        &[][..],
        &["ABBA"],
        &["abba", "0"],
        &["abba", "4"],
        &["abba", "-1"],
        &["abba", "01"],
        &["abba", "2", "3"],
        &["repeat", "hid"],
    ] {
        assert!(schedule(bad).is_none());
    }
}

#[test]
fn viewer_comparison_is_fixed_and_preserves_the_previous_endpoint() {
    let parse = |values: &[&str]| Run::viewer_compare(values.iter().map(OsString::from));
    for bad in [&[][..], &["once"], &["hid"], &["abba", "3"]] {
        assert!(parse(bad).is_none());
    }
    let runs = parse(&["abba"]).unwrap();
    assert_eq!(runs.len(), 12);
    for (i, run) in runs.iter().enumerate() {
        assert_eq!(
            run.mode,
            [Mode::Array, Mode::Hid, Mode::Hid, Mode::Array][i % 4]
        );
        assert_eq!((run.number, run.total), (i + 1, 12));
        for step in [ShiftDown, Press] {
            assert_eq!(START.safe_in_trial(run.mode, step, i > 0), i == 0);
            assert_eq!(B.safe_in_trial(run.mode, step, i > 0), i > 0);
            assert!(!A.safe_in_trial(run.mode, step, i > 0));
        }
        assert!(A.safe_in_trial(run.mode, Drag, i > 0));
        assert!(!B.safe_in_trial(run.mode, Drag, i > 0));
        for step in [Release, ShiftUp] {
            assert!(B.safe_in_trial(run.mode, step, i > 0));
            assert!(!A.safe_in_trial(run.mode, step, i > 0));
        }
    }
}

#[test]
fn one_fresh_local_space_press_and_release_per_start() {
    use State::*;
    assert_eq!(Idle.space(true, true, false), SpaceDown);
    assert_eq!(SpaceDown.space(false, true, false), Started);
    assert_eq!(Idle.space(false, true, false), Stop);
    assert_eq!(SpaceDown.space(true, true, false), Stop);
    for state in [Idle, SpaceDown, Started, Releasing, Stop] {
        for down in [false, true] {
            assert_eq!(state.space(down, false, false), Stop);
            assert_eq!(state.space(down, true, true), Stop);
            if matches!(state, Started | Releasing | Stop) {
                assert_eq!(state.space(down, true, false), Stop);
            }
        }
    }
}

#[test]
fn supervised_trial_is_one_fixed_hid_gesture() {
    let args = |items: &[&str]| {
        items
            .iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
            .into_iter()
    };
    let run = Run::viewer_once(args(&["once"])).unwrap();
    assert_eq!((run.mode, run.number, run.total), (Mode::Hid, 1, 1));
    assert!(Run::schedule(args(&["once"])).is_none());
    for bad in [
        &[][..],
        &["hid"],
        &["abba"],
        &["once", "2"],
        &["once", "once"],
    ] {
        assert!(Run::viewer_once(args(bad)).is_none());
    }
}

#[test]
fn supervised_confirmation_needs_two_complete_gestures() {
    use State::*;
    let path = [
        (Idle, true, true, ConfirmDown),
        (ConfirmDown, true, false, Confirmed),
        (Confirmed, false, true, SpaceDown),
        (SpaceDown, false, false, Started),
    ];
    for (state, enter, down, next) in path {
        assert_eq!(state.viewer(enter, down, true, false), next);
        assert_eq!(state.viewer(!enter, down, true, false), Stop);
        assert_eq!(state.viewer(enter, !down, true, false), Stop);
        assert_eq!(state.viewer(enter, down, false, false), Stop);
        assert_eq!(state.viewer(enter, down, true, true), Stop);
    }
    for state in [Started, Releasing, Stop] {
        assert_eq!(state.viewer(true, true, true, false), Stop);
    }
    assert_eq!(Confirmed.space(true, true, false), Stop);
}

#[test]
fn one_fixed_sequence_per_mode() {
    for (name, mode) in ["separate", "array", "combined", "hid"]
        .into_iter()
        .zip(MODES)
    {
        assert_eq!(Mode::parse(name), Some(mode));
        assert_eq!(
            mode.calls(),
            if mode == Mode::Separate {
                &ORDER[..]
            } else {
                &[ShiftDown, Press, Drag, Release, ShiftUp]
            }
        );
        assert!(START.safe_before(mode, ShiftDown));
        assert_eq!(START.safe_before(mode, Press), mode != Mode::Separate);
        assert!(A.safe_before(mode, Drag));
        assert!(B.safe_before(mode, Release));
        assert!(!A.safe_before(mode, Release));
        assert!(!Pixel(0, 0).safe_before(mode, ShiftDown));
    }
    assert!(A.safe_before(Mode::Separate, Press));
    for bad in ["", "hid 10", "repeat", "0,0", "key", "HID"] {
        assert_eq!(Mode::parse(bad), None);
    }
}

#[test]
fn only_left_shift_and_absolute_left_drag_in_nine_bytes() {
    let mut held = Held::default();
    let reports = Mode::Hid
        .calls()
        .iter()
        .map(|&step| {
            let report = SCREEN.report(step, held);
            held.apply(step);
            report
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reports,
        [
            [2, 2, 0, 0, 0, 0, 0, 0, 0],
            [1, 1, 0x10, 0x14, 0x90, 0x11, 0, 0, 0],
            [1, 1, 0x10, 0x3c, 0xd0, 0x17, 0, 0, 0],
            [1, 0, 0x10, 0x3c, 0xd0, 0x17, 0, 0, 0],
            [2, 0, 0, 0, 0, 0, 0, 0, 0],
        ]
    );
    assert_eq!(held, Held::default());
}

#[test]
fn abort_after_any_prefix_releases_only_held_controls_in_reverse_order() {
    for mode in MODES {
        for end in 0..=mode.calls().len() {
            let mut held = Held::default();
            for &step in &mode.calls()[..end] {
                held.apply(step);
            }
            let mut releases = held.releases();
            if let Some(point) = held.left {
                assert_eq!(releases.next(), Some(Release));
                let neutral = SCREEN.report(Release, held);
                assert_eq!(&neutral[..2], &[1, 0]);
                let last = SCREEN.report(if point == A { Press } else { Drag }, held);
                assert_eq!(neutral[2..], last[2..]);
                held.apply(Release);
            }
            if held.shift {
                assert_eq!(releases.next(), Some(ShiftUp));
                held.apply(ShiftUp);
            }
            assert_eq!(releases.next(), None);
            assert_eq!(held, Held::default());
        }
    }
}

#[test]
fn both_resolutions_address_the_shown_pixels() {
    for Pixel(w, h) in [
        Pixel(800, 600),
        Pixel(2232, 1198),
        Pixel(5120, 2880),
        Pixel(16384, 16384),
    ] {
        let screen = Screen {
            size: Pixel(w, h),
            origin: Pixel((w - 640) / 2, (h - 360) / 2),
        };
        for (step, p) in [(Press, A), (Drag, B)] {
            let (x, y) = screen.absolute(p);
            let report = screen.report(step, Held::default());
            for (code, offset, size, target) in [
                (x, 2, w, p.0 + screen.origin.0),
                (y, 4, h, p.1 + screen.origin.1),
            ] {
                let v = u16::from_le_bytes([report[offset], report[offset + 1]]);
                assert!(v <= 32767);
                assert_eq!(code * size / 65536, target);
                assert_eq!(i32::from(v) * size / 32768, target);
            }
        }
    }
}

#[test]
fn both_button_edges_match_button_at_and_cleanup_never_moves() {
    for (edge, motion, at) in [(Press, Position, A), (Release, Drag, B)] {
        assert_eq!(motion.pixel(), Some(at));
        assert_eq!(
            Mode::Array.packet(edge, false),
            Some(Packet::Array { motion })
        );
        assert_eq!(
            Mode::Combined.packet(edge, false),
            Some(Packet::Combined { at })
        );
        assert_eq!(Mode::Separate.packet(edge, false), Some(Packet::Single));
    }
    for mode in MODES {
        for step in ORDER {
            let packet = mode.packet(step, true);
            if mode != Mode::Hid && matches!(step, Release | ShiftUp) {
                assert_eq!(packet, Some(Packet::Single));
            } else {
                assert_eq!(packet, None);
            }
            assert_eq!(mode.packet(step, false).is_none(), mode == Mode::Hid);
        }
    }
}

#[test]
fn elapsed_time_starts_at_the_call_containing_each_event() {
    for mode in MODES {
        let mut trace = trial(mode);
        for &step in mode.calls() {
            let mut c = call(step);
            if mode == Mode::Hid {
                c.complete += 2; // The initial API returned pending.
            }
            trace.submit(step, c).unwrap();
            assert!(!trace.received(step));
            if step == Press && mode != Mode::Separate {
                trace.observe(message(Position, 1206)).unwrap();
                assert!(trace.received(Position));
                assert!(!trace.received(Press));
            }
            trace.observe(event(step)).unwrap();
            assert!(trace.received(step));
        }
        let csv = output(&trace);
        assert!(trace.complete());
        assert!(csv.contains("#valid=true\n"));
        assert!(!csv.contains("trial="));
        assert!(csv.contains("number,event,submit_qpc,message_qpc,us,target_x,target_y,client_x,client_y,shift,left,repeat,match,extra,return_qpc,dispatch_qpc\n"));
        assert_eq!(
            csv.lines().filter(|s| s.starts_with("#call,")).count(),
            mode.calls().len()
        );
        assert_eq!(csv.contains("#call,Position,"), mode == Mode::Separate);
        assert_eq!(
            csv.contains("#position_to_press_submit_us=10.000\n"),
            mode == Mode::Separate
        );
        assert!(csv.contains(if mode == Mode::Separate {
            "Position,1100,1110,1.000"
        } else {
            "Position,1200,1206,0.600"
        }));
        assert!(
            csv.contains("1,ShiftDown,1000,1010,1.000,,,,,true,false,false,true,false,1002,1011\n")
        );
        assert!(csv.contains(
            "3,Press,1200,1210,1.000,160,140,160,140,true,true,false,true,false,1202,1211\n"
        ));
        assert!(csv.contains(
            "5,Release,1400,1410,1.000,480,190,480,190,true,false,false,true,false,1402,1411\n"
        ));
        assert!(
            csv.contains("6,ShiftUp,1500,1510,1.000,,,,,false,false,false,true,false,1502,1511\n")
        );
        assert!(csv.contains(if mode == Mode::Hid {
            "#call,ShiftDown,1000,1002,1004\n"
        } else {
            "#call,ShiftDown,1000,1002,1002\n"
        }));
        assert!(csv.contains(if mode == Mode::Separate {
            "#position_to_press_us=11.000"
        } else {
            "#position_to_press_us=1.000"
        }));
        assert!(csv.ends_with("#ordered=true,missing=0,duplicates=0,unsent=0\n"));
    }
}

#[test]
fn abba_csv_keeps_trials_and_pending_completions_separate() {
    let runs = Run::schedule([OsString::from("abba")].into_iter()).unwrap();
    let mut bytes = vec![];
    for run in runs {
        let mut trace = Trace::new(run);
        let base = run.number as i64 * 10_000_000;
        for &step in run.mode.calls() {
            let submit = base + call(step).submit;
            let returned = submit + 2;
            let complete = returned + if run.mode == Mode::Hid { 2 } else { 0 };
            trace
                .submit(
                    step,
                    Call {
                        submit,
                        returned,
                        complete,
                    },
                )
                .unwrap();
            if step == Press && run.number != 2 {
                trace.observe(message(Position, submit + 6)).unwrap();
            }
            if step == Release && run.number != 3 {
                trace.observe(message(Drag, submit + 6)).unwrap();
            }
            trace.observe(message(step, complete + 8)).unwrap();
        }
        trace.write(&mut bytes, 10_000_000, SCREEN, None).unwrap();
    }
    let csv = String::from_utf8(bytes).unwrap();
    assert_eq!(csv.matches("#mode=").count(), 4);
    assert_eq!(csv.matches("#valid=true\n").count(), 4);
    assert_eq!(csv.matches("\n1,ShiftDown,").count(), 4);
    assert_eq!(csv.matches("#call,").count(), 20);
    assert_eq!(csv.matches("#missing,Position,").count(), 1);
    assert_eq!(csv.matches(",duplicates=1,").count(), 3);
    // With --nocapture this synthetic block can also check the offline reader.
    print!("{csv}");
}

#[test]
fn submitted_does_not_count_as_received_even_on_the_last_step() {
    for mode in MODES {
        let mut trace = through(mode, Release);
        trace.submit(ShiftUp, call(ShiftUp)).unwrap();
        assert!(!trace.received(ShiftUp));
        assert!(!trace.complete());
        let csv = output(&trace);
        assert!(csv.contains("#call,ShiftUp,1500,1502,1502\n"));
        assert!(csv.contains("#missing,ShiftUp,1500\n"));
        assert!(!csv.contains("ShiftUp,1500,1510"));
        assert!(csv.contains("#valid=false\n"));
    }
    let mut trace = through(Mode::Separate, ShiftDown);
    trace.submit(Position, call(Position)).unwrap();
    assert!(trace.submit(Press, call(Press)).is_err());
    assert!(!trace.received(Position));
    assert!(!trace.received(Press));
}

#[test]
fn only_the_move_sharing_a_press_can_be_absent() {
    for mode in [Mode::Array, Mode::Combined, Mode::Hid] {
        let trace = through(mode, ShiftUp);
        assert!(trace.complete());
        assert!(!trace.received(Position));
        let csv = output(&trace);
        assert!(csv.contains("#missing,Position,1200\n"));
        assert!(csv.contains("#valid=true\n"));
        assert!(csv.ends_with("missing=1,duplicates=0,unsent=0\n"));
    }
    let mut trace = through(Mode::Hid, Press);
    assert_eq!(trace.movement(A), Position);
    assert_eq!(trace.movement(B), Drag);
    assert!(trace.observe(message(Position, 1214)).is_err());
    assert!(!trace.received(Position));
    assert!(output(&trace).ends_with("#ordered=false,missing=0,duplicates=0,unsent=3\n"));
}

#[test]
fn redundant_absolute_move_at_release_does_not_replace_button_up() {
    for mode in [Mode::Array, Mode::Combined, Mode::Hid] {
        let mut trace = through(mode, Drag);
        trace.submit(Release, call(Release)).unwrap();
        trace
            .observe(Message {
                left: false,
                ..message(Drag, 1405)
            })
            .unwrap();
        assert!(!trace.received(Release));
        trace.observe(event(Release)).unwrap();
        trace.submit(ShiftUp, call(ShiftUp)).unwrap();
        trace.observe(event(ShiftUp)).unwrap();
        assert!(trace.complete());
        let csv = output(&trace);
        assert!(csv.contains("4,Drag,,1405,,480,190,480,190,true,false,false,false,true,,1406\n"));
        assert!(csv.ends_with("#ordered=true,missing=1,duplicates=1,unsent=0\n"));
    }
}

#[test]
fn late_duplicates_or_unrelated_motion_invalidate_an_otherwise_complete_trial() {
    for step in ORDER {
        let mut trace = through(Mode::Separate, ShiftUp);
        assert!(trace.complete());
        assert!(trace.observe(message(step, 1600)).is_err());
        assert!(!trace.complete());
        assert!(output(&trace).contains("#valid=false\n"));
    }
    let mut trace = through(Mode::Hid, Drag);
    assert!(
        trace
            .observe(Message {
                left: false,
                ..message(Drag, 1350)
            })
            .is_err()
    );
    let mut trace = through(Mode::Array, Press);
    assert!(trace.observe(message(Press, 1250)).is_err());
}

#[test]
fn rejects_broken_call_and_window_chronology() {
    let mut trace = trial(Mode::Array);
    assert!(
        trace
            .submit(
                ShiftDown,
                Call {
                    complete: 1005,
                    ..call(ShiftDown)
                }
            )
            .is_err()
    );
    for (submit, returned, complete) in [(0, 0, 0), (1000, 999, 1002), (1000, 1002, 1001)] {
        let mut trace = trial(Mode::Hid);
        assert!(
            trace
                .submit(
                    ShiftDown,
                    Call {
                        submit,
                        returned,
                        complete
                    }
                )
                .is_err()
        );
        assert!(!trace.complete());
    }
    for (at, dispatch) in [(1001, 1003), (1003, 1004), (1005, 1004)] {
        let mut trace = trial(Mode::Hid);
        trace
            .submit(
                ShiftDown,
                Call {
                    complete: 1005,
                    ..call(ShiftDown)
                },
            )
            .unwrap();
        assert!(
            trace
                .observe(Message {
                    at,
                    dispatch,
                    ..event(ShiftDown)
                })
                .is_err()
        );
        assert!(!trace.received(ShiftDown));
    }
    let mut trace = through(Mode::Array, ShiftDown);
    assert!(
        trace
            .submit(
                Press,
                Call {
                    submit: 1010,
                    ..call(Press)
                }
            )
            .is_err()
    );
    let mut trace = trial(Mode::Array);
    trace.submit(ShiftDown, call(ShiftDown)).unwrap();
    trace
        .observe(Message {
            at: 1002,
            dispatch: 1002,
            ..event(ShiftDown)
        })
        .unwrap();
    assert!(trace.received(ShiftDown)); // Equal ticks are possible.
    assert!(trace.submit(ShiftDown, call(ShiftDown)).is_err());
}

#[test]
fn loss_of_focus_after_all_messages_invalidates_the_trial() {
    let trace = through(Mode::Separate, ShiftUp);
    let mut bytes = vec![];
    trace
        .write(&mut bytes, 10_000_000, SCREEN, Some("focus lost\nlate"))
        .unwrap();
    let csv = String::from_utf8(bytes).unwrap();
    assert!(csv.contains("#aborted=focus lost late\n#valid=false\n#ordered=true,missing=0"));
}

#[test]
fn wrong_click_retains_real_signed_coordinates_and_state() {
    let mut trace = through(Mode::Array, ShiftDown);
    trace.submit(Press, call(Press)).unwrap();
    let at = Pixel::from_message((42 << 16) | 0xfffc);
    assert_eq!(at, Pixel(-4, 42));
    assert!(
        trace
            .observe(Message {
                pixel: Some(at),
                shift: false,
                ..event(Press)
            })
            .is_err()
    );
    assert!(!trace.received(Press));
    assert!(output(&trace).contains("160,140,-4,42,false,true,false,false"));
    for bad in [
        Message {
            shift: false,
            ..event(Press)
        },
        Message {
            left: false,
            ..event(Drag)
        },
        Message {
            left: true,
            ..event(Release)
        },
        Message {
            shift: true,
            ..event(ShiftUp)
        },
        Message {
            repeat: true,
            ..event(ShiftDown)
        },
        Message {
            left: true,
            ..event(Position)
        },
    ] {
        let mut trace = trial(Mode::Separate);
        assert!(trace.observe(bad).is_err());
        let mut trace = trial(Mode::Separate);
        for step in ORDER {
            trace.submit(step, call(step)).unwrap();
            if step == bad.step {
                assert!(trace.observe(bad).is_err());
                assert!(!trace.received(step));
                break;
            }
            trace.observe(event(step)).unwrap();
        }
    }
}
