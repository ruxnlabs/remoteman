//! A Linux controller's keys and axes (evdev codes) as the protocol's state. Nothing here touches
//! a device: `linux.rs` reads them and feeds this.
//!
//! The kernel's drivers agree on most of it (Documentation/input/gamepad.rst): the left stick on
//! X/Y, the D-pad on HAT0X/HAT0Y or its own four keys, sticks down and right positive. Where they
//! differ, the device's own axes and maker say which it is ([`Layout::of`]), the way SDL tells
//! them apart for a pad it has no entry for.

use crate::{State, button, stick};

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const SYN_DROPPED: u16 = 0x03;

pub const BTN_SOUTH: u16 = 0x130;
pub const BTN_EAST: u16 = 0x131;
/// Also named BTN_X: Xbox pads' drivers send it for X, which is the west button.
pub const BTN_NORTH: u16 = 0x133;
/// Also named BTN_Y.
pub const BTN_WEST: u16 = 0x134;
pub const BTN_TL: u16 = 0x136;
pub const BTN_TR: u16 = 0x137;
pub const BTN_TL2: u16 = 0x138;
pub const BTN_TR2: u16 = 0x139;
pub const BTN_SELECT: u16 = 0x13a;
pub const BTN_START: u16 = 0x13b;
pub const BTN_MODE: u16 = 0x13c;
pub const BTN_THUMBL: u16 = 0x13d;
pub const BTN_THUMBR: u16 = 0x13e;
pub const BTN_DPAD_UP: u16 = 0x220;
pub const BTN_DPAD_DOWN: u16 = 0x221;
pub const BTN_DPAD_LEFT: u16 = 0x222;
pub const BTN_DPAD_RIGHT: u16 = 0x223;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_RY: u16 = 0x04;
pub const ABS_RZ: u16 = 0x05;
pub const ABS_GAS: u16 = 0x09;
pub const ABS_BRAKE: u16 = 0x0a;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;
pub const ABS_HAT2X: u16 = 0x14;
pub const ABS_HAT2Y: u16 = 0x15;

const SONY: u16 = 0x054c;
const NINTENDO: u16 = 0x057e;

/// What a key or an axis of a controller is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Control {
    /// One of the protocol's buttons, by its bit.
    Button(u16),
    LeftX,
    LeftY,
    RightX,
    RightY,
    LeftTrigger,
    RightTrigger,
    /// The D-pad as two axes: left and up negative.
    HatX,
    HatY,
    /// A trigger that is only a key (the pad has no axis for it).
    LeftPull,
    RightPull,
}

impl Control {
    /// An axis's value as a fraction of its range (`min` to `max`, as the device gives them):
    /// 0 to 1 for a trigger; -1 to 1 for the rest, 0 at the range's middle (which is 0 itself
    /// where the range has it, as -32768 to 32767 does, and 128 of 0 to 255). A key: 1 down, 0 up.
    pub fn fraction(self, value: i32, min: i32, max: i32) -> f32 {
        if matches!(self, Control::Button(_) | Control::LeftPull | Control::RightPull) {
            return (value != 0) as u8 as f32;
        }
        if max <= min {
            return 0.0;
        }
        let (value, min, max) = (value.clamp(min, max) as f64, min as f64, max as f64);
        if matches!(self, Control::LeftTrigger | Control::RightTrigger) {
            return ((value - min) / (max - min)) as f32;
        }
        let middle = if min < 0.0 && max > 0.0 { 0.0 } else { ((min + max + 1.0) / 2.0).floor() };
        let reach = if value < middle { middle - min } else { max - middle };
        if reach <= 0.0 { 0.0 } else { ((value - middle) / reach) as f32 }
    }
}

/// Which of a controller's codes is which control.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Layout {
    right: (u16, u16),
    /// The triggers' axes, left then right; none on a pad whose triggers are keys.
    triggers: Option<(u16, u16)>,
    west: u16,
    north: u16,
}

impl Layout {
    /// From the device's maker (its USB vendor number) and the axes it has.
    pub fn of(vendor: u16, axes: &[u16]) -> Self {
        let has = |code: u16| axes.contains(&code);
        // The right stick is on RX/RY, with the triggers on Z/RZ (Xbox and PlayStation pads) or
        // on HAT2Y/HAT2X (where the kernel's document puts them). A pad without RX/RY keeps
        // Z/RZ for its right stick and has its triggers on BRAKE/GAS (Xbox pads over Bluetooth
        // with no driver of their own, and pads made for Android).
        let (right, triggers) = if has(ABS_RX) && has(ABS_RY) {
            let triggers = if has(ABS_Z) && has(ABS_RZ) {
                Some((ABS_Z, ABS_RZ))
            } else if has(ABS_HAT2Y) && has(ABS_HAT2X) {
                Some((ABS_HAT2Y, ABS_HAT2X))
            } else {
                None
            };
            ((ABS_RX, ABS_RY), triggers)
        } else {
            ((ABS_Z, ABS_RZ), (has(ABS_BRAKE) && has(ABS_GAS)).then_some((ABS_BRAKE, ABS_GAS)))
        };
        // The protocol's X is the west button and its Y the north one, whatever is printed on
        // them. Sony's and Nintendo's drivers name the keys by where they are; the Xbox ones
        // (and what imitates them) by their letters, so there X arrives as BTN_NORTH.
        let (west, north) = if matches!(vendor, SONY | NINTENDO) { (BTN_WEST, BTN_NORTH) } else { (BTN_NORTH, BTN_WEST) };
        Self { right, triggers, west, north }
    }

    /// What a key is; `None` for one the protocol has no place for.
    pub fn key(&self, code: u16) -> Option<Control> {
        Some(Control::Button(match code {
            BTN_SOUTH => button::A,
            BTN_EAST => button::B,
            c if c == self.west => button::X,
            c if c == self.north => button::Y,
            BTN_TL => button::LEFT_SHOULDER,
            BTN_TR => button::RIGHT_SHOULDER,
            BTN_SELECT => button::BACK,
            BTN_START => button::START,
            BTN_MODE => button::GUIDE,
            BTN_THUMBL => button::LEFT_THUMB,
            BTN_THUMBR => button::RIGHT_THUMB,
            BTN_DPAD_UP => button::DPAD_UP,
            BTN_DPAD_DOWN => button::DPAD_DOWN,
            BTN_DPAD_LEFT => button::DPAD_LEFT,
            BTN_DPAD_RIGHT => button::DPAD_RIGHT,
            // A pad with trigger axes sends these keys as well, at the first touch: the axis says more.
            BTN_TL2 if self.triggers.is_none() => return Some(Control::LeftPull),
            BTN_TR2 if self.triggers.is_none() => return Some(Control::RightPull),
            _ => return None,
        }))
    }

    /// What an axis is; `None` for one the protocol has no place for.
    pub fn axis(&self, code: u16) -> Option<Control> {
        Some(match code {
            ABS_X => Control::LeftX,
            ABS_Y => Control::LeftY,
            ABS_HAT0X => Control::HatX,
            ABS_HAT0Y => Control::HatY,
            c if c == self.right.0 => Control::RightX,
            c if c == self.right.1 => Control::RightY,
            c if self.triggers.is_some_and(|t| t.0 == c) => Control::LeftTrigger,
            c if self.triggers.is_some_and(|t| t.1 == c) => Control::RightTrigger,
            _ => return None,
        })
    }
}

/// A controller as its device last said it was, in the device's own directions.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Reading {
    buttons: u16,
    hat: (f32, f32),
    pulled: (bool, bool),
    triggers: (f32, f32),
    left: (f32, f32),
    right: (f32, f32),
}

impl Reading {
    /// A control is at `value` now ([`Control::fraction`]).
    pub fn set(&mut self, control: Control, value: f32) {
        match control {
            Control::Button(bit) if value != 0.0 => self.buttons |= bit,
            Control::Button(bit) => self.buttons &= !bit,
            Control::LeftX => self.left.0 = value,
            Control::LeftY => self.left.1 = value,
            Control::RightX => self.right.0 = value,
            Control::RightY => self.right.1 = value,
            Control::LeftTrigger => self.triggers.0 = value,
            Control::RightTrigger => self.triggers.1 = value,
            Control::HatX => self.hat.0 = value,
            Control::HatY => self.hat.1 = value,
            Control::LeftPull => self.pulled.0 = value != 0.0,
            Control::RightPull => self.pulled.1 = value != 0.0,
        }
    }

    /// The protocol's state: the D-pad's axes as its four buttons, a trigger that is a key as a
    /// trigger pulled all the way, the sticks up positive (a device's are down positive).
    pub fn state(&self) -> State {
        let mut buttons = self.buttons;
        for (on, bit) in [(self.hat.1 < -0.5, button::DPAD_UP), (self.hat.1 > 0.5, button::DPAD_DOWN), (self.hat.0 < -0.5, button::DPAD_LEFT), (self.hat.0 > 0.5, button::DPAD_RIGHT)] {
            if on {
                buttons |= bit;
            }
        }
        let pull = |axis: f32, key: bool| if key { 1.0 } else { axis };
        let (left_x, left_y) = stick(self.left.0, 0.0 - self.left.1);
        let (right_x, right_y) = stick(self.right.0, 0.0 - self.right.1);
        State { buttons, left_trigger: pull(self.triggers.0, self.pulled.0), right_trigger: pull(self.triggers.1, self.pulled.1), left_x, left_y, right_x, right_y }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An Xbox pad as the kernel's xpad driver shows it, and a DualSense as hid-playstation does.
    const XBOX: [u16; 8] = [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y];
    const MICROSOFT: u16 = 0x045e;

    fn press(layout: &Layout, codes: &[u16]) -> u16 {
        let mut r = Reading::default();
        for c in codes {
            r.set(layout.key(*c).unwrap_or_else(|| panic!("key {c:#x} has no place")), 1.0);
        }
        r.state().buttons
    }

    #[test]
    fn every_button_has_the_protocols_bit() {
        let l = Layout::of(MICROSOFT, &XBOX);
        for (code, bit) in [
            (BTN_DPAD_UP, 0x0001), (BTN_DPAD_DOWN, 0x0002), (BTN_DPAD_LEFT, 0x0004), (BTN_DPAD_RIGHT, 0x0008),
            (BTN_START, 0x0010), (BTN_SELECT, 0x0020), (BTN_THUMBL, 0x0040), (BTN_THUMBR, 0x0080),
            (BTN_TL, 0x0100), (BTN_TR, 0x0200), (BTN_MODE, 0x0400),
            (BTN_SOUTH, 0x1000), (BTN_EAST, 0x2000),
        ] {
            assert_eq!(press(&l, &[code]), bit, "key {code:#x}");
        }
        assert_eq!(press(&l, &[BTN_SOUTH, BTN_TR, BTN_START]), 0x1210);
        // Released again.
        let mut r = Reading::default();
        r.set(l.key(BTN_SOUTH).unwrap(), 1.0);
        r.set(l.key(BTN_SOUTH).unwrap(), 0.0);
        assert!(r.state().neutral());
        // Keys the protocol has no place for: a paddle, a share button.
        assert_eq!(l.key(0x2c0), None);
        assert_eq!(l.key(0x135), None);
    }

    #[test]
    fn x_is_the_west_button_and_y_the_north_one_on_every_make() {
        // An Xbox pad's X arrives as BTN_NORTH (the driver goes by the letter), Y as BTN_WEST.
        let xbox = Layout::of(MICROSOFT, &XBOX);
        assert_eq!(press(&xbox, &[BTN_NORTH]), button::X);
        assert_eq!(press(&xbox, &[BTN_WEST]), button::Y);
        // A pad of no known make is taken for one of those.
        assert_eq!(press(&Layout::of(0, &XBOX), &[BTN_NORTH]), button::X);
        // Sony's square is BTN_WEST and its triangle BTN_NORTH; Nintendo's Y is west, its X north.
        for vendor in [SONY, NINTENDO] {
            let l = Layout::of(vendor, &XBOX);
            assert_eq!(press(&l, &[BTN_WEST]), button::X);
            assert_eq!(press(&l, &[BTN_NORTH]), button::Y);
            assert_eq!(press(&l, &[BTN_SOUTH]), button::A);
            assert_eq!(press(&l, &[BTN_EAST]), button::B);
        }
    }

    #[test]
    fn the_hat_is_the_dpad() {
        let l = Layout::of(MICROSOFT, &XBOX);
        let dpad = |x: i32, y: i32| {
            let mut r = Reading::default();
            r.set(Control::HatX, l.axis(ABS_HAT0X).unwrap().fraction(x, -1, 1));
            r.set(Control::HatY, l.axis(ABS_HAT0Y).unwrap().fraction(y, -1, 1));
            r.state().buttons
        };
        assert_eq!(dpad(0, 0), 0);
        assert_eq!(dpad(0, -1), button::DPAD_UP);
        assert_eq!(dpad(0, 1), button::DPAD_DOWN);
        assert_eq!(dpad(-1, 0), button::DPAD_LEFT);
        assert_eq!(dpad(1, 0), button::DPAD_RIGHT);
        assert_eq!(dpad(1, -1), button::DPAD_UP | button::DPAD_RIGHT);
    }

    #[test]
    fn sticks_are_minus_one_to_one_with_right_and_up_positive() {
        let l = Layout::of(MICROSOFT, &XBOX);
        let at = |lx: i32, ly: i32, rx: i32, ry: i32| {
            let mut r = Reading::default();
            for (code, v) in [(ABS_X, lx), (ABS_Y, ly), (ABS_RX, rx), (ABS_RY, ry)] {
                let c = l.axis(code).unwrap();
                r.set(c, c.fraction(v, -32768, 32767));
            }
            let s = r.state();
            (s.left_x, s.left_y, s.right_x, s.right_y)
        };
        // A device's stick is down positive: pushed up it reads its least, and that is +1 here.
        assert_eq!(at(32767, -32768, -32768, 32767), (1.0, 1.0, -1.0, -1.0));
        // 0 is the middle exactly, and no "-0" comes of turning it over.
        assert_eq!(at(0, 0, 0, 0), (0.0, 0.0, 0.0, 0.0));
        let (x, y, ..) = at(16384, 0, 0, 0);
        assert!((x - 0.5).abs() < 0.001 && y == 0.0 && y.is_sign_positive(), "{x} {y}");
        let (x, y, ..) = at(-16384, -8192, 0, 0);
        assert_eq!((x, y), (-0.5, 0.25));
        // Out of the range a device declared: held to it.
        assert_eq!(at(40000, -40000, 0, 0), (1.0, 1.0, 0.0, 0.0));
        // A pad whose axes run 0 to 255 (a DualSense): 128 is the middle.
        let c = l.axis(ABS_Y).unwrap();
        let mut r = Reading::default();
        r.set(c, c.fraction(128, 0, 255));
        assert_eq!(r.state().left_y, 0.0);
        r.set(c, c.fraction(0, 0, 255));
        assert_eq!(r.state().left_y, 1.0);
        r.set(c, c.fraction(255, 0, 255));
        assert_eq!(r.state().left_y, -1.0);
    }

    #[test]
    fn a_stick_near_its_middle_is_at_its_middle() {
        let mut r = Reading::default();
        r.set(Control::LeftX, 0.03);
        r.set(Control::LeftY, -0.03);
        assert!(r.state().neutral());
        // Past the dead zone it is what it is, not stretched.
        r.set(Control::LeftX, 0.06);
        assert_eq!((r.state().left_x, r.state().left_y), (0.06, 0.03));
    }

    #[test]
    fn triggers_are_nought_to_one() {
        let l = Layout::of(MICROSOFT, &XBOX);
        let (lt, rt) = (l.axis(ABS_Z).unwrap(), l.axis(ABS_RZ).unwrap());
        assert_eq!((lt, rt), (Control::LeftTrigger, Control::RightTrigger));
        let mut r = Reading::default();
        r.set(lt, lt.fraction(1023, 0, 1023));
        r.set(rt, rt.fraction(51, 0, 255));
        let s = r.state();
        assert_eq!((s.left_trigger, s.right_trigger), (1.0, 0.2));
        assert_eq!(lt.fraction(0, 0, 255), 0.0);
        // With axes for them, the keys the same triggers also press are left alone.
        assert_eq!(l.key(BTN_TL2), None);
        assert_eq!(l.key(BTN_TR2), None);
    }

    #[test]
    fn a_pad_whose_triggers_are_keys_pulls_them_all_the_way() {
        // A Switch Pro Controller: two sticks, a hat, no trigger axes.
        let l = Layout::of(NINTENDO, &[ABS_X, ABS_Y, ABS_RX, ABS_RY, ABS_HAT0X, ABS_HAT0Y]);
        assert_eq!(l.axis(ABS_Z), None);
        let mut r = Reading::default();
        r.set(l.key(BTN_TL2).unwrap(), 1.0);
        assert_eq!((r.state().left_trigger, r.state().right_trigger), (1.0, 0.0));
        r.set(l.key(BTN_TL2).unwrap(), 0.0);
        r.set(l.key(BTN_TR2).unwrap(), 1.0);
        assert_eq!((r.state().left_trigger, r.state().right_trigger), (0.0, 1.0));
    }

    #[test]
    fn the_right_stick_and_the_triggers_are_found_where_a_pad_keeps_them() {
        // An Xbox pad over Bluetooth with no driver of its own: right stick on Z/RZ, triggers on BRAKE/GAS.
        let l = Layout::of(MICROSOFT, &[ABS_X, ABS_Y, ABS_Z, ABS_RZ, ABS_GAS, ABS_BRAKE, ABS_HAT0X, ABS_HAT0Y]);
        assert_eq!((l.axis(ABS_Z), l.axis(ABS_RZ)), (Some(Control::RightX), Some(Control::RightY)));
        assert_eq!((l.axis(ABS_BRAKE), l.axis(ABS_GAS)), (Some(Control::LeftTrigger), Some(Control::RightTrigger)));
        // Triggers where the kernel's document has them.
        let l = Layout::of(0, &[ABS_X, ABS_Y, ABS_RX, ABS_RY, ABS_HAT2X, ABS_HAT2Y]);
        assert_eq!((l.axis(ABS_HAT2Y), l.axis(ABS_HAT2X)), (Some(Control::LeftTrigger), Some(Control::RightTrigger)));
        assert_eq!((l.axis(ABS_RX), l.axis(ABS_RY)), (Some(Control::RightX), Some(Control::RightY)));
        // An axis the protocol has no place for: a wheel, a throttle.
        assert_eq!(l.axis(0x06), None);
    }
}
