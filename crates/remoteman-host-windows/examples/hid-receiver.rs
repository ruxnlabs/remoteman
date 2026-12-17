//! Usage: hid-receiver.exe [SECONDS] > NEW.csv (1..240, default 120).
//! Use a single-monitor Windows x64 test console. With the prompt in focus,
//! press and release Space locally. Esc ends the run. One claim per launch.
//!
//! These are untagged observations in the receiver window. Local and virtual
//! hardware may both contribute. The coordinates come from the button
//! message, in physical client pixels (also screen pixels in this window).
//! The two QPC samples mark dequeue and entry into the window procedure.
//! This mode opens no device. No mode sends input or translates characters.
//!
//! hid-receiver.exe --desktop [SECONDS] (1..240, default 180) instead shows
//! a passive window for two clicks and a Shift-drag. No lab authorization.
//! stdout is one JSON summary. Message origins do not identify a device.
//!
//! hid-receiver.exe --relative [SECONDS] (1..240, default 180) checks
//! foreground WM_INPUT on one mouse with report 4 capabilities. Move in
//! all four directions, click and drag with the left button, then release.
//! Only the final aggregate JSON is written. Wheel counts are optional.
//! The mouse interface is opened with access 0 to query HID capabilities.

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
#[path = "hid-receiver/desktop.rs"]
mod desktop;
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
#[allow(dead_code)] // The host side of Scope is built by remoteman-host.
#[path = "../src/hid/guard.rs"]
mod guard;
#[cfg(any(test, all(windows, target_arch = "x86_64")))]
#[path = "hid-receiver/relative.rs"]
mod relative;
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
#[path = "hid-receiver/window.rs"]
mod window;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
fn main() -> anyhow::Result<()> {
    window::run()
}

#[cfg(not(any(test, all(windows, target_arch = "x86_64"))))]
fn main() {
    eprintln!("hid-receiver requires Windows x64.");
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Lab(u32),
    Desktop(u32),
    Relative(u32),
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn mode(args: impl Iterator<Item = std::ffi::OsString>, limit: u32) -> Option<Mode> {
    let mut args = args.peekable();
    let passive = args.next_if(|arg| arg == "--desktop" || arg == "--relative");
    let seconds = match args.next() {
        Some(arg) => arg.to_str()?.parse().ok()?,
        None if passive.is_some() => 180,
        None => 120,
    };
    if args.next().is_some() || !(1..=limit).contains(&seconds) {
        return None;
    }
    Some(match passive {
        Some(flag) if flag == "--relative" => Mode::Relative(seconds),
        Some(_) => Mode::Desktop(seconds),
        None => Mode::Lab(seconds),
    })
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
mod measurement {
    use std::io::{self, Write};

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum State {
        Prompt,
        Pressed,
        Ready(i64),
        Active(i64),
        Stopped(&'static str),
    }

    impl State {
        pub fn stop(self, reason: &'static str) -> Self {
            match self {
                Self::Stopped(_) => self,
                _ => Self::Stopped(reason),
            }
        }

        pub fn deadline(self) -> Option<i64> {
            match self {
                Self::Ready(end) | Self::Active(end) => Some(end),
                _ => None,
            }
        }

        pub fn space(self, down: bool, local: bool, bits: isize, end: i64) -> Self {
            // One fresh press and its release. Reject auto-repeat, Alt and
            // inconsistent previous-state or transition bits.
            let flags = (bits as u32) >> 29;
            if local && bits as u16 == 1 {
                match (self, down, flags) {
                    (Self::Prompt, true, 0) => return Self::Pressed,
                    (Self::Pressed, false, 6) => return Self::Ready(end),
                    _ => {}
                }
            }
            self.stop("invalid_start")
        }

        pub fn query(&mut self, claim: bool, now: i64) -> i64 {
            match *self {
                Self::Ready(end) | Self::Active(end) if now >= end => {
                    *self = Self::Stopped("timeout")
                }
                Self::Ready(end) if claim => {
                    *self = Self::Active(end);
                    return end;
                }
                Self::Active(end) if !claim => return end,
                _ => {}
            }
            0
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Edge {
        ButtonDown,
        ButtonUp,
        KeyDown,
        KeyUp,
        Repeat,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Sample {
        pub edge: Edge,
        pub point: Option<(i32, i32)>,
        pub shift: bool,
        pub dispatch: i64,
    }

    impl Sample {
        pub fn button(down: bool, l: isize, w: usize, dispatch: i64) -> Self {
            const MK_SHIFT: usize = 0x0004;
            // GET_X_LPARAM and GET_Y_LPARAM sign-extend each word.
            Self {
                edge: if down {
                    Edge::ButtonDown
                } else {
                    Edge::ButtonUp
                },
                point: Some((i32::from(l as i16), i32::from((l >> 16) as i16))),
                shift: w & MK_SHIFT != 0,
                dispatch,
            }
        }

        pub fn key(down: bool, bits: isize, shift: bool, dispatch: i64) -> Self {
            let edge = if !down {
                Edge::KeyUp
            } else if bits & (1 << 30) != 0 {
                Edge::Repeat
            } else {
                Edge::KeyDown
            };
            Self {
                edge,
                point: None,
                shift,
                dispatch,
            }
        }
    }

    #[derive(Clone, Copy, Default, PartialEq, Debug)]
    pub struct Counts {
        pub presses: usize,
        pub releases: usize,
        pub keys_down: usize,
        pub keys_up: usize,
        pub repeats: usize,
        pub press: Option<Sample>,
        pub release: Option<Sample>,
        pub shift: bool,
    }

    #[derive(Default)]
    pub struct Capture {
        pub counts: Counts,
        rows: Vec<(i64, Sample)>,
    }

    impl Capture {
        pub fn record(&mut self, get: i64, sample: Sample) -> bool {
            if self.rows.len() == u16::MAX as usize || sample.dispatch < get {
                return false;
            }
            let totals = &mut self.counts;
            match sample.edge {
                Edge::ButtonDown => {
                    totals.presses += 1;
                    totals.press = Some(sample);
                }
                Edge::ButtonUp => {
                    totals.releases += 1;
                    totals.release = Some(sample);
                }
                Edge::KeyDown => totals.keys_down += 1,
                Edge::KeyUp => totals.keys_up += 1,
                Edge::Repeat => totals.repeats += 1,
            }
            totals.shift = sample.shift;
            self.rows.push((get, sample));
            true
        }

        pub fn write(
            &self,
            mut out: impl Write,
            hz: i64,
            (w, h): (u32, u32),
            reason: &str,
        ) -> io::Result<()> {
            writeln!(out, "#rm-hid-window-v1,{hz},{w},{h}")?;
            writeln!(out, "kind,get,dispatch,client_x,client_y,shift")?;
            for (get, sample) in &self.rows {
                let kind = match sample.edge {
                    Edge::ButtonDown => "button_down",
                    Edge::ButtonUp => "button_up",
                    Edge::KeyDown => "key_down",
                    Edge::KeyUp => "key_up",
                    Edge::Repeat => "key_repeat",
                };
                write!(out, "{kind},{get},{},", sample.dispatch)?;
                match sample.point {
                    Some((x, y)) => write!(out, "{x},{y},")?,
                    None => write!(out, ",,")?,
                }
                writeln!(out, "{}", u8::from(sample.shift))?;
            }
            let c = self.counts;
            writeln!(
                out,
                "#end,{reason},button_down={},button_up={},key_down={},key_up={},key_repeat={}",
                c.presses, c.releases, c.keys_down, c.keys_up, c.repeats
            )?;
            out.flush()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::measurement::*;
    const RELEASE: isize = 0xc0000001u32 as isize;

    #[test]
    fn passive_modes_require_one_explicit_flag_and_all_modes_are_bounded() {
        use super::{Mode, mode};
        let parse = |s: &str| mode(s.split_whitespace().map(Into::into), 240);
        assert_eq!(parse(""), Some(Mode::Lab(120)));
        assert_eq!(parse("1"), Some(Mode::Lab(1)));
        assert_eq!(parse("--desktop"), Some(Mode::Desktop(180)));
        assert_eq!(parse("--desktop 240"), Some(Mode::Desktop(240)));
        assert_eq!(parse("--relative"), Some(Mode::Relative(180)));
        assert_eq!(parse("--relative 1"), Some(Mode::Relative(1)));
        assert_eq!(parse("--relative 240"), Some(Mode::Relative(240)));
        for invalid in [
            "0",
            "241",
            "--desktop 0",
            "--desktop 241",
            "--desktop 1 2",
            "--relative 0",
            "--relative 241",
            "--relative 10 20",
            "--desktop --relative",
            "--relative --desktop",
            "1 --desktop",
            "--other",
        ] {
            assert_eq!(parse(invalid), None);
        }
    }

    #[test]
    fn only_a_fresh_local_pair_can_be_claimed_once() {
        let down = State::Prompt.space(true, true, 1, 80);
        assert_eq!(down, State::Pressed);
        for mut state in [
            State::Prompt,
            down,
            State::Prompt.space(false, true, RELEASE, 80),
            State::Prompt.space(true, false, 1, 80),
            down.space(false, false, RELEASE, 80),
            down.space(true, true, 1, 80),
            down.space(false, true, 1, 80),
            State::Prompt.space(true, true, 1 | (1 << 30), 80),
            State::Prompt.space(true, true, 2, 80),
        ] {
            assert_eq!(state.query(true, 5), 0);
        }
        let mut state = down.space(false, true, RELEASE, 80);
        assert_eq!(state.query(false, 5), 0);
        assert_eq!(state.query(true, 6), 80);
        assert_eq!(state.query(true, 7), 0);
        assert_eq!(state.query(false, 79), 80);
        assert_eq!(state.query(false, 80), 0);
        assert_eq!(state.query(false, 10), 0);
        assert_eq!(state.deadline(), None);
    }

    #[test]
    fn revocation_is_terminal_even_mid_start() {
        for state in [State::Pressed, State::Ready(99), State::Active(99)] {
            let mut lost = state.stop("focus").space(false, true, RELEASE, 99);
            assert_eq!(lost, State::Stopped("focus"));
            assert_eq!(lost.query(true, 8), 0);
            assert_eq!(lost.query(false, 8), 0);
        }
    }

    #[test]
    fn actual_edges_signed_coordinates_and_no_key_values_or_ids() {
        let mut capture = Capture::default();
        let press = Sample::button(true, 0xfffe_ffffu32 as isize, 0x10005, 2);
        let release = Sample::button(false, 0x7fff_8000, 0x10008, 4);
        assert!(capture.record(1, press));
        assert!(capture.record(3, release));
        assert!(capture.record(5, Sample::key(true, 1, true, 6)));
        assert!(capture.record(7, Sample::key(true, 1 << 30, true, 8)));
        assert!(capture.record(9, Sample::key(false, RELEASE, false, 10)));
        assert!(!capture.record(11, release));
        assert_eq!(capture.counts.press, Some(press));
        assert_eq!(capture.counts.release, Some(release));
        let mut csv = Vec::new();
        capture
            .write(&mut csv, 10000000, (1920, 1080), "esc")
            .unwrap();
        assert_eq!(
            String::from_utf8(csv).unwrap(),
            "#rm-hid-window-v1,10000000,1920,1080\nkind,get,dispatch,client_x,client_y,shift\n\
             button_down,1,2,-1,-2,1\nbutton_up,3,4,-32768,32767,0\nkey_down,5,6,,,1\n\
             key_repeat,7,8,,,1\nkey_up,9,10,,,0\n\
             #end,esc,button_down=1,button_up=1,key_down=1,key_up=1,key_repeat=1\n"
        );
    }
}
