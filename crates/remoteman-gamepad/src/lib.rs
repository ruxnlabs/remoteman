//! Game controllers held at this device, sent to the computer (docs/PROTOCOL.md, "Game
//! controllers"), the way the Apple viewers do it (apple/Shared/Gamepads.swift):
//!
//! - each controller gets the lowest free pad number from 0 to 3, and keeps it until it goes; a
//!   fifth is left out;
//! - a state goes when a controller is first seen, whenever it changes, and every 100 ms while
//!   anything is off neutral;
//! - a controller that is unplugged, and every controller when the session ends, is sent as gone
//!   (flags 0, the rest 0);
//! - while the controllers aren't the computer's (the window lost the keyboard), nothing goes,
//!   and what was held is let go first: a neutral state for each pad that wasn't neutral.
//!
//! [`State`] is one controller as the wire has it and [`Tracker`] decides what goes when; neither
//! touches a device or a clock, and the tests are of them. [`Pads`] is the thread that reads the
//! controllers (evdev on Linux, XInput on Windows) and sends what the tracker says, without the
//! window's thread: a change goes the moment the device reports it, and at most 250 times a
//! second for each pad.

use std::time::{Duration, Instant};

pub use remoteman_proto::input::Event;

pub mod evdev;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", windows, test))]
mod pads;
#[cfg(windows)]
pub mod xinput;

#[cfg(any(target_os = "linux", windows))]
pub use pads::Pads;

/// The protocol's buttons: XInput's bits.
pub mod button {
    pub const DPAD_UP: u16 = 0x0001;
    pub const DPAD_DOWN: u16 = 0x0002;
    pub const DPAD_LEFT: u16 = 0x0004;
    pub const DPAD_RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const BACK: u16 = 0x0020;
    pub const LEFT_THUMB: u16 = 0x0040;
    pub const RIGHT_THUMB: u16 = 0x0080;
    pub const LEFT_SHOULDER: u16 = 0x0100;
    pub const RIGHT_SHOULDER: u16 = 0x0200;
    pub const GUIDE: u16 = 0x0400;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
}

/// How many controllers the protocol has numbers for.
pub const PADS: usize = 4;
/// A state that isn't neutral is sent again this often.
pub const REPEAT: Duration = Duration::from_millis(100);
/// A stick this close to its middle is at its middle. GameController hands the Apple viewers a
/// stick that reads 0 at rest; evdev and XInput give what the stick's sensor says, which never
/// quite rests there, and a pad that is never neutral would be sent ten times a second for ever.
pub const DEAD: f32 = 0.05;

/// A stick's place with the dead zone taken out: the middle if it is within [`DEAD`] of it,
/// otherwise as it is.
pub fn stick(x: f32, y: f32) -> (f32, f32) {
    if x.hypot(y) < DEAD { (0.0, 0.0) } else { (x, y) }
}

/// One controller as the wire has it: the buttons' bits ([`button`]), triggers 0 to 1, sticks -1
/// to 1 with right and up positive.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct State {
    pub buttons: u16,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
}

impl State {
    /// Nothing pressed, pulled or pushed.
    pub fn neutral(&self) -> bool {
        *self == Self::default()
    }

    /// The event that says pad `pad` is in this state.
    pub fn event(&self, pad: u8) -> Event {
        Event::Gamepad { pad, flags: 1, buttons: self.buttons, left_trigger: self.left_trigger, right_trigger: self.right_trigger, left_x: self.left_x, left_y: self.left_y, right_x: self.right_x, right_y: self.right_y }
    }
}

/// The event that says pad `pad` was unplugged: bit 0 of the flags clear, the rest 0.
pub fn gone(pad: u8) -> Event {
    Event::Gamepad { pad, flags: 0, buttons: 0, left_trigger: 0.0, right_trigger: 0.0, left_x: 0.0, left_y: 0.0, right_x: 0.0, right_y: 0.0 }
}

struct Slot<K> {
    key: K,
    state: State,
    /// What the computer was last told this pad's state is, and when; `None` while it doesn't
    /// know of the pad.
    sent: Option<(State, Instant)>,
}

/// Which controller is which pad, and what the computer is to be told when. `K` is whatever
/// tells this device's controllers apart.
pub struct Tracker<K> {
    slots: [Option<Slot<K>>; PADS],
}

impl<K: Copy + PartialEq> Default for Tracker<K> {
    fn default() -> Self {
        Self { slots: std::array::from_fn(|_| None) }
    }
}

impl<K: Copy + PartialEq> Tracker<K> {
    fn slot(&mut self, key: K) -> Option<(u8, &mut Slot<K>)> {
        self.slots.iter_mut().enumerate().find_map(|(i, s)| s.as_mut().filter(|s| s.key == key).map(|s| (i as u8, s)))
    }

    /// A controller was found: its pad number (the lowest free), or `None` if four are in use.
    pub fn plug(&mut self, key: K) -> Option<u8> {
        if let Some((pad, _)) = self.slot(key) {
            return Some(pad);
        }
        let free = self.slots.iter().position(Option::is_none)?;
        self.slots[free] = Some(Slot { key, state: State::default(), sent: None });
        Some(free as u8)
    }

    /// A controller went: the pad it was, and what tells the computer so if it knew of it.
    pub fn unplug(&mut self, key: K) -> Option<(u8, Option<Event>)> {
        let (pad, slot) = self.slot(key)?;
        let known = slot.sent.is_some();
        self.slots[pad as usize] = None;
        Some((pad, known.then(|| gone(pad))))
    }

    /// A controller's state now. Nothing for one that has no pad number.
    pub fn set(&mut self, key: K, state: State) {
        if let Some((_, slot)) = self.slot(key) {
            slot.state = state;
        }
    }

    /// What is to go now, while the controllers are the computer's: a pad it doesn't know of, a
    /// state that changed, and one off neutral that last went [`REPEAT`] ago.
    pub fn due(&mut self, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        for (pad, slot) in self.slots.iter_mut().enumerate() {
            let Some(slot) = slot else { continue };
            let due = match slot.sent {
                None => true,
                Some((was, at)) => was != slot.state || (!slot.state.neutral() && now.saturating_duration_since(at) >= REPEAT),
            };
            if due {
                slot.sent = Some((slot.state, now));
                events.push(slot.state.event(pad as u8));
            }
        }
        events
    }

    /// How long until [`Tracker::due`] has something (nothing at all: there is something now),
    /// or `None` if it won't until a controller changes.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.slots
            .iter()
            .flatten()
            .filter_map(|slot| match slot.sent {
                None => Some(Duration::ZERO),
                Some((was, _)) if was != slot.state => Some(Duration::ZERO),
                Some((_, at)) if !slot.state.neutral() => Some((at + REPEAT).saturating_duration_since(now)),
                Some(_) => None,
            })
            .min()
    }

    /// The controllers stop being the computer's for a while (the window lost the keyboard):
    /// what lets go of everything held there, a neutral state for each pad that wasn't neutral.
    /// The pads stay plugged in there, and [`Tracker::due`] says how they are when they are the
    /// computer's again.
    pub fn rest(&mut self, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        for (pad, slot) in self.slots.iter_mut().enumerate() {
            if let Some(slot) = slot
                && slot.sent.is_some_and(|(was, _)| !was.neutral())
            {
                slot.sent = Some((State::default(), now));
                events.push(State::default().event(pad as u8));
            }
        }
        events
    }

    /// The session ends: every pad the computer knew of is gone.
    pub fn leave(&mut self) -> Vec<Event> {
        let known = self.slots.iter().enumerate().filter(|(_, s)| s.as_ref().is_some_and(|s| s.sent.is_some())).map(|(pad, _)| gone(pad as u8)).collect();
        self.forget();
        known
    }

    /// What device key currently owns `pad`, if plugged in.
    pub fn key(&self, pad: u8) -> Option<K> {
        self.slots.get(pad as usize).and_then(|s| s.as_ref().map(|s| s.key))
    }

    /// `(pad, key)` pairs for every currently plugged controller.
    pub fn plugged(&self) -> Vec<(u8, K)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| s.as_ref().map(|s| (i as u8, s.key))).collect()
    }

    /// Another computer, or none: nothing has been told to it. The pads keep their numbers.
    pub fn forget(&mut self) {
        for slot in self.slots.iter_mut().flatten() {
            slot.sent = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(buttons: u16) -> State {
        State { buttons, ..State::default() }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_state_is_the_protocols_event_field_for_field() {
        let s = State { buttons: button::A | button::DPAD_UP, left_trigger: 0.25, right_trigger: 1.0, left_x: -1.0, left_y: 0.5, right_x: 0.75, right_y: -0.5 };
        assert_eq!(s.event(2), Event::Gamepad { pad: 2, flags: 1, buttons: 0x1001, left_trigger: 0.25, right_trigger: 1.0, left_x: -1.0, left_y: 0.5, right_x: 0.75, right_y: -0.5 });
        // As the wire has it: 29 bytes, little-endian (docs/PROTOCOL.md, input type 10).
        let mut bytes = Vec::new();
        s.event(2).write(&mut bytes);
        assert_eq!(bytes[..4], [10, 2, 1, 0x01]);
        assert_eq!(bytes.len(), 29);
        assert_eq!(bytes[5..9], 0.25f32.to_le_bytes());
        assert!(!s.neutral());
        assert!(State::default().neutral());
        assert_eq!(State::default().event(0), Event::Gamepad { pad: 0, flags: 1, buttons: 0, left_trigger: 0.0, right_trigger: 0.0, left_x: 0.0, left_y: 0.0, right_x: 0.0, right_y: 0.0 });
    }

    #[test]
    fn a_pad_that_is_gone_has_its_connected_bit_clear_and_the_rest_nought() {
        assert_eq!(gone(3), Event::Gamepad { pad: 3, flags: 0, buttons: 0, left_trigger: 0.0, right_trigger: 0.0, left_x: 0.0, left_y: 0.0, right_x: 0.0, right_y: 0.0 });
    }

    #[test]
    fn the_buttons_are_xinputs_bits() {
        use button::*;
        assert_eq!(
            [DPAD_UP, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT, START, BACK, LEFT_THUMB, RIGHT_THUMB, LEFT_SHOULDER, RIGHT_SHOULDER, GUIDE, A, B, X, Y],
            [0x0001, 0x0002, 0x0004, 0x0008, 0x0010, 0x0020, 0x0040, 0x0080, 0x0100, 0x0200, 0x0400, 0x1000, 0x2000, 0x4000, 0x8000]
        );
    }

    #[test]
    fn the_dead_zone_is_round_and_stretches_nothing() {
        assert_eq!(stick(0.03, -0.03), (0.0, 0.0));
        assert_eq!(stick(0.04, 0.04), (0.04, 0.04));
        assert_eq!(stick(-1.0, 0.0), (-1.0, 0.0));
    }

    #[test]
    fn each_controller_gets_the_lowest_free_pad_and_a_fifth_gets_none() {
        let mut t = Tracker::default();
        assert_eq!([t.plug('a'), t.plug('b'), t.plug('c'), t.plug('d'), t.plug('e')], [Some(0), Some(1), Some(2), Some(3), None]);
        // Found twice: the same pad.
        assert_eq!(t.plug('b'), Some(1));
        // One goes: the others keep their numbers, and the next takes the one let go.
        assert_eq!(t.unplug('b'), Some((1, None)));
        assert_eq!(t.plug('e'), Some(1));
        assert_eq!(t.unplug('a').map(|u| u.0), Some(0));
        assert_eq!(t.plug('f'), Some(0));
        // One that never had a number.
        assert_eq!(t.unplug('z'), None);
    }

    #[test]
    fn a_pad_is_sent_when_found_when_it_changes_and_every_100_ms_off_neutral() {
        let mut t = Tracker::default();
        let t0 = Instant::now();
        t.plug(7);
        // Found: its state goes at once, neutral or not.
        assert_eq!(t.wait(t0), Some(Duration::ZERO));
        assert_eq!(t.due(t0), [State::default().event(0)]);
        // Neutral and told: nothing more, however long.
        assert_eq!(t.wait(t0), None);
        assert_eq!(t.due(t0 + ms(5000)), []);
        // A change goes at once; the same state again doesn't.
        t.set(7, pressed(button::A));
        assert_eq!(t.wait(t0 + ms(5000)), Some(Duration::ZERO));
        assert_eq!(t.due(t0 + ms(5000)), [pressed(button::A).event(0)]);
        t.set(7, pressed(button::A));
        assert_eq!(t.due(t0 + ms(5050)), []);
        // Held: again 100 ms after it last went, and not before.
        assert_eq!(t.wait(t0 + ms(5050)), Some(ms(50)));
        assert_eq!(t.due(t0 + ms(5099)), []);
        assert_eq!(t.due(t0 + ms(5100)), [pressed(button::A).event(0)]);
        assert_eq!(t.due(t0 + ms(5199)), []);
        assert_eq!(t.due(t0 + ms(5200)), [pressed(button::A).event(0)]);
        // Let go: the neutral state once, and no repeats of it.
        t.set(7, State::default());
        assert_eq!(t.due(t0 + ms(5210)), [State::default().event(0)]);
        assert_eq!(t.wait(t0 + ms(5210)), None);
        assert_eq!(t.due(t0 + ms(9000)), []);
    }

    #[test]
    fn pads_are_sent_apart_each_under_its_own_number() {
        let mut t = Tracker::default();
        let t0 = Instant::now();
        t.plug("first");
        t.plug("second");
        t.due(t0);
        t.set("second", State { left_x: 1.0, ..State::default() });
        assert_eq!(t.due(t0 + ms(10)), [State { left_x: 1.0, ..State::default() }.event(1)]);
        t.set("first", pressed(button::Y));
        assert_eq!(t.due(t0 + ms(20)), [pressed(button::Y).event(0)]);
        // Both held: each is repeated when its own 100 ms are up.
        assert_eq!(t.due(t0 + ms(110)), [State { left_x: 1.0, ..State::default() }.event(1)]);
        assert_eq!(t.due(t0 + ms(120)), [pressed(button::Y).event(0)]);
        // A state for a controller without a number changes nothing.
        t.set("third", pressed(button::B));
        assert_eq!(t.due(t0 + ms(125)), []);
    }

    #[test]
    fn an_unplugged_pad_is_sent_as_gone_if_the_computer_knew_of_it() {
        let mut t = Tracker::default();
        let t0 = Instant::now();
        t.plug(1);
        t.plug(2);
        t.set(2, pressed(button::B));
        t.due(t0);
        assert_eq!(t.unplug(2), Some((1, Some(gone(1)))));
        // It isn't repeated after that, and the other is untouched.
        assert_eq!(t.due(t0 + ms(500)), []);
        // One that came and went while the controllers weren't the computer's: nothing to say.
        t.plug(3);
        assert_eq!(t.unplug(3), Some((1, None)));
    }

    #[test]
    fn when_the_window_loses_the_keyboard_what_was_held_is_let_go_and_comes_back_after() {
        let mut t = Tracker::default();
        let t0 = Instant::now();
        t.plug(1);
        t.plug(2);
        t.set(1, pressed(button::A));
        t.due(t0);
        // Only the pad that was off neutral needs a word: a neutral state, still plugged in.
        assert_eq!(t.rest(t0 + ms(10)), [State::default().event(0)]);
        assert_eq!(t.rest(t0 + ms(11)), []);
        // Back, the button still held: its state goes again; the other pad was neutral all along.
        assert_eq!(t.due(t0 + ms(2000)), [pressed(button::A).event(0)]);
        // Back with everything let go meanwhile: nothing to say.
        t.rest(t0 + ms(2010));
        t.set(1, State::default());
        assert_eq!(t.due(t0 + ms(4000)), []);
    }

    #[test]
    fn when_the_session_ends_every_pad_the_computer_knew_of_is_gone() {
        let mut t = Tracker::default();
        let t0 = Instant::now();
        t.plug(1);
        t.plug(2);
        t.set(2, pressed(button::X));
        t.due(t0);
        t.plug(3);
        // The third was never sent.
        assert_eq!(t.leave(), [gone(0), gone(1)]);
        assert_eq!(t.leave(), []);
        // The next session hears of all three, under the numbers they had.
        assert_eq!(t.due(t0 + ms(1000)), [State::default().event(0), pressed(button::X).event(1), State::default().event(2)]);
    }
}
