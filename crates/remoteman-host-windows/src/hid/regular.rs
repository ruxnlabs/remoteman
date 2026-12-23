//! One serial desktop input stream. Keep each held key and mouse chord on
//! its original device, even when the pointer or display mode changes.

use super::{Button, Event, Held, NkroReport, Port, Report, Screen};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Protocol {
    V2,
    V3,
    V4,
}

impl Protocol {
    #[allow(dead_code)]
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::V2 => "hid-v2",
            Self::V3 => "hid-v3",
            Self::V4 => "hid-v4",
        }
    }

    fn relative(self) -> bool {
        matches!(self, Self::V3 | Self::V4)
    }

    fn v4(self) -> bool {
        self == Self::V4
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Route {
    Native,
    Report(u8),
    Ignore,
    Refuse,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pointer {
    Native,
    Absolute(Screen),
    Relative,
}

#[derive(Default)]
struct Relative {
    x: f64,
    y: f64,
    wheel: f64,
    pan: f64,
}

#[derive(Default)]
struct ScrollRemainder {
    wheel: f64,
    pan: f64,
}

fn relative_report(buttons: u8, dx: i16, dy: i16, wheel: i8, pan: i8) -> Report {
    let [xl, xh] = dx.to_le_bytes();
    let [yl, yh] = dy.to_le_bytes();
    [4, buttons, xl, xh, yl, yh, wheel as u8, pan as u8, 0]
}

fn consumer_bit(usage: u16) -> Option<u8> {
    match usage {
        0x7f => Some(1 << 0), // Mute
        0x80 => Some(1 << 1), // Volume Up
        0x81 => Some(1 << 2), // Volume Down
        _ => None,
    }
}

fn nkro_key_supported(usage: u8) -> bool {
    matches!(
        usage,
        0x04..=0x65 | 0x67 | 0x68..=0x73 | 0x85 | 0x87..=0x91
    )
}

pub(super) struct Router<P> {
    port: P,
    protocol: Protocol,
    held: Held,
    nkro_bitmap: [u8; 19],
    consumer: u8,
    native_keys: BTreeSet<u16>,
    // The next press follows the last move. A chord keeps its original
    // owner even if the viewer changes capture mode before releasing.
    display: u8,
    pointer: Pointer,
    owner: Option<Pointer>,
    relative: Option<Relative>,
    abs_scroll: ScrollRemainder,
    last: Instant,
}

impl<P: Port> Router<P> {
    #[allow(dead_code)]
    pub(super) fn new(port: P, relative: bool, now: Instant) -> Self {
        Self::with_version(
            port,
            if relative { Protocol::V3 } else { Protocol::V2 },
            now,
        )
    }

    pub(super) fn with_version(port: P, protocol: Protocol, now: Instant) -> Self {
        Self {
            port,
            protocol,
            held: Held::default(),
            nkro_bitmap: [0; 19],
            consumer: 0,
            native_keys: BTreeSet::new(),
            display: 0,
            pointer: Pointer::Native,
            owner: None,
            relative: protocol.relative().then(Relative::default),
            abs_scroll: ScrollRemainder::default(),
            last: now,
        }
    }

    fn hid_held(&self) -> bool {
        self.held.mods != 0
            || self.held.keys != [0; 6]
            || self.nkro_bitmap != [0; 19]
            || self.consumer != 0
            || (self.held.buttons != 0 && self.owner != Some(Pointer::Native))
    }

    fn expired(&self, now: Instant) -> bool {
        self.hid_held() && now.saturating_duration_since(self.last) >= Duration::from_secs(2)
    }

    pub(super) fn maintain(&mut self, live: bool, now: Instant) -> bool {
        if !self.hid_held() {
            return true;
        }
        if !live || self.expired(now) {
            return false;
        }
        if now.saturating_duration_since(self.last) >= Duration::from_millis(500) {
            if !self.port.heartbeat() {
                return false;
            }
            self.last = now;
        }
        true
    }

    fn submit(&mut self, next: Held, report: Report, now: Instant) -> Route {
        if !self.port.write(report) {
            // The caller must drop this writer. The driver releases the
            // state it actually accepted, including an ambiguous last write.
            return Route::Failed;
        }
        self.held = next;
        self.last = now;
        Route::Report(report[0])
    }

    fn submit_nkro(&mut self, mods: u8, bitmap: [u8; 19], now: Instant) -> Route {
        let mut report: NkroReport = [0; 21];
        report[0] = 2;
        report[1] = mods;
        report[2..].copy_from_slice(&bitmap);
        if !self.port.write_nkro(report) {
            return Route::Failed;
        }
        self.held.mods = mods;
        self.nkro_bitmap = bitmap;
        self.last = now;
        Route::Report(2)
    }

    fn key_v4(&mut self, usage: u16, down: bool, now: Instant) -> Route {
        if let Some(bit) = consumer_bit(usage) {
            let held = self.consumer & bit != 0;
            if held == down {
                return Route::Ignore;
            }
            let next = self.consumer ^ bit;
            let report = [5, next, 0, 0, 0, 0, 0, 0, 0];
            if !self.port.write(report) {
                return Route::Failed;
            }
            self.consumer = next;
            self.last = now;
            return Route::Report(5);
        }

        let Ok(key) = u8::try_from(usage) else {
            return if down {
                self.native_keys.insert(usage);
                Route::Native
            } else {
                Route::Ignore
            };
        };

        let mut mods = self.held.mods;
        let mut bitmap = self.nkro_bitmap;
        if (0xe0..=0xe7).contains(&key) {
            let mask = 1u8 << (key - 0xe0);
            if (mods & mask != 0) == down {
                return Route::Ignore;
            }
            mods ^= mask;
        } else if nkro_key_supported(key) {
            let idx = (key >> 3) as usize;
            let mask = 1u8 << (key & 7);
            if (bitmap[idx] & mask != 0) == down {
                return Route::Ignore;
            }
            bitmap[idx] ^= mask;
        } else {
            if !down {
                return Route::Ignore;
            }
            self.native_keys.insert(usage);
            return Route::Native;
        }

        // The desktop writer must never emit a secure-attention chord (Ctrl+Alt+Del).
        let del_held = bitmap[0x4c >> 3] & (1u8 << (0x4c & 7)) != 0;
        if down && mods & 0x11 != 0 && mods & 0x44 != 0 && del_held {
            return Route::Refuse;
        }
        self.submit_nkro(mods, bitmap, now)
    }

    fn key(&mut self, usage: u16, down: bool, now: Instant) -> Route {
        if self.native_keys.contains(&usage) {
            if !down {
                self.native_keys.remove(&usage);
            }
            return Route::Native;
        }
        if self.protocol.v4() {
            return self.key_v4(usage, down, now);
        }
        let mut next = self.held;
        // The v2/v3 keyboard is a six-key array. Volume uses consumer usages
        // on Windows. Do not lose, evict or move a seventh key mid-hold.
        if matches!(usage, 0x7f..=0x81)
            || (down
                && matches!(usage, 0x04..=0x65 | 0x68..=0x73 | 0x87..=0x8b)
                && !next.keys.contains(&0)
                && !next.keys.contains(&(usage as u8)))
        {
            if !down {
                return Route::Ignore;
            }
            self.native_keys.insert(usage);
            return Route::Native;
        }
        let Some(report) = next.keyboard(usage, down) else {
            // Windows owns typematic repeat on this device. A redundant
            // down is not a new press, and an orphan up has no owner.
            return Route::Ignore;
        };
        // The desktop writer must never emit a secure-attention chord.
        if down && next.mods & 0x11 != 0 && next.mods & 0x44 != 0 && next.keys.contains(&0x4c) {
            return Route::Refuse;
        }
        self.submit(next, report, now)
    }

    fn select(&mut self, pointer: Pointer) {
        if pointer != Pointer::Relative
            && let Some(relative) = &mut self.relative
        {
            *relative = Relative::default();
        }
        if !matches!(pointer, Pointer::Absolute(_)) {
            self.abs_scroll = ScrollRemainder::default();
        }
        self.pointer = pointer;
    }

    // Called on the same worker after a native button transition. Windows
    // may reject the down, or both the up and its release-only retry.
    pub(super) fn native_button(&mut self, button: Button, held: bool) {
        debug_assert!(matches!(self.owner, None | Some(Pointer::Native)));
        self.held.button(button, held);
        self.owner = (self.held.buttons != 0).then_some(Pointer::Native);
    }

    fn move_by(&mut self, dx: f32, dy: f32, now: Instant) -> Route {
        if !dx.is_finite() || !dy.is_finite() {
            return Route::Refuse;
        }
        let Some(relative) = &mut self.relative else {
            self.pointer = Pointer::Native;
            return Route::Native;
        };
        // A zero delta marks entry into relative capture, even if the
        // first thing the player does is press a button.
        if dx == 0.0 && dy == 0.0 {
            *relative = Relative::default();
            self.pointer = Pointer::Relative;
            return if self.owner == Some(Pointer::Native) {
                Route::Native
            } else {
                Route::Ignore
            };
        }
        let x = relative.x + f64::from(dx);
        let y = relative.y + f64::from(dy);
        // Validate before narrowing. Neither a wrapped axis nor an
        // arbitrarily long sequence of reports is a valid mouse sample.
        if x.abs() >= 32768.0 || y.abs() >= 32768.0 {
            return Route::Refuse;
        }
        self.pointer = Pointer::Relative;
        if self.owner == Some(Pointer::Native) {
            return Route::Native;
        }
        relative.x = x.fract();
        relative.y = y.fract();
        let (x, y) = (x as i16, y as i16);
        if (x, y) == (0, 0) {
            return Route::Ignore;
        }
        // A game can hide the pointer during an absolute drag. The other
        // mouse can move, but never inherit the held bits.
        let buttons = if self.owner == Some(Pointer::Relative) {
            self.held.buttons
        } else {
            0
        };
        self.submit(self.held, relative_report(buttons, x, y, 0, 0), now)
    }

    fn scroll(&mut self, dx: f32, dy: f32, now: Instant) -> Route {
        if !dx.is_finite() || !dy.is_finite() {
            return Route::Refuse;
        }
        let target = self.owner.unwrap_or(self.pointer);
        if self.protocol.v4() {
            match target {
                Pointer::Relative => {
                    let Some(relative) = &mut self.relative else {
                        return Route::Native;
                    };
                    let v_px = relative.wheel - f64::from(dy);
                    let h_px = relative.pan + f64::from(dx);
                    let v_turns = (v_px / 50.0).trunc();
                    let h_turns = (h_px / 50.0).trunc();
                    if !(-127.0..=127.0).contains(&v_turns)
                        || !(-127.0..=127.0).contains(&h_turns)
                    {
                        return Route::Refuse;
                    }
                    relative.wheel = v_px - v_turns * 50.0;
                    relative.pan = h_px - h_turns * 50.0;
                    if v_turns == 0.0 && h_turns == 0.0 {
                        return Route::Ignore;
                    }
                    return self.submit(
                        self.held,
                        relative_report(self.held.buttons, 0, 0, v_turns as i8, h_turns as i8),
                        now,
                    );
                }
                Pointer::Absolute(_) => {
                    let v_px = self.abs_scroll.wheel - f64::from(dy);
                    let h_px = self.abs_scroll.pan + f64::from(dx);
                    let v_turns = (v_px / 50.0).trunc();
                    let h_turns = (h_px / 50.0).trunc();
                    if !(-127.0..=127.0).contains(&v_turns)
                        || !(-127.0..=127.0).contains(&h_turns)
                    {
                        return Route::Refuse;
                    }
                    self.abs_scroll.wheel = v_px - v_turns * 50.0;
                    self.abs_scroll.pan = h_px - h_turns * 50.0;
                    if v_turns == 0.0 && h_turns == 0.0 {
                        return Route::Ignore;
                    }
                    return self.submit(
                        self.held,
                        [
                            3,
                            self.held.buttons,
                            0,
                            0,
                            0,
                            0,
                            v_turns as i8 as u8,
                            h_turns as i8 as u8,
                            0,
                        ],
                        now,
                    );
                }
                Pointer::Native => return Route::Native,
            }
        }
        // Keep both axes of a diagonal scroll together on the native path for v2/v3.
        if dx != 0.0 || target != Pointer::Relative {
            return Route::Native;
        }
        let Some(relative) = &mut self.relative else {
            return Route::Native;
        };
        let pixels = relative.wheel - f64::from(dy);
        let turns = (pixels / 50.0).trunc();
        if !(-127.0..=127.0).contains(&turns) {
            return Route::Refuse;
        }
        relative.wheel = pixels - turns * 50.0;
        if turns == 0.0 {
            return Route::Ignore;
        }
        self.submit(
            self.held,
            relative_report(self.held.buttons, 0, 0, turns as i8, 0),
            now,
        )
    }

    fn button(
        &mut self,
        button: Button,
        down: bool,
        at: Option<(f32, f32)>,
        screen: Option<Screen>,
        now: Instant,
    ) -> Route {
        let mut next = self.held;
        if !next.button(button, down) {
            return Route::Ignore;
        }
        let position = match (screen, at) {
            (Some(s), Some((x, y))) => s.point(x, y).map(|p| (s, p)),
            _ => None,
        };
        if let Some((x, y)) = at
            && (!x.is_finite()
                || !y.is_finite()
                || !(0.0..=1.0).contains(&x)
                || !(0.0..=1.0).contains(&y))
        {
            return if down { Route::Refuse } else { Route::Failed };
        }
        if at.is_some() {
            match self.owner {
                // A native release-only retry cannot confirm an HID pixel.
                // Leave subsequent plain clicks with the native injector.
                Some(Pointer::Native) => self.select(Pointer::Native),
                // A relative release carries no position, even on a newly
                // visible desktop. Only an actual move can change the target.
                Some(Pointer::Relative) if down => return Route::Refuse,
                Some(Pointer::Relative) => {}
                _ => self.select(position.map_or(Pointer::Native, |(s, _)| Pointer::Absolute(s))),
            }
        } else if matches!(self.pointer, Pointer::Absolute(s) if Some(s) != screen) {
            self.select(Pointer::Native);
        }
        let owner = self.owner.unwrap_or(self.pointer);
        let report = match owner {
            Pointer::Native => {
                self.held = next;
                self.owner = (next.buttons != 0).then_some(owner);
                return Route::Native;
            }
            Pointer::Relative => relative_report(next.buttons, 0, 0, 0, 0),
            Pointer::Absolute(_) if let Some((s, p)) = position => s.absolute(p, next.buttons),
            Pointer::Absolute(_) if down && at.is_some() => {
                return Route::Refuse;
            }
            Pointer::Absolute(_) => [3, next.buttons, 0, 0, 0, 0, 0, 0, 0],
        };
        self.owner = (next.buttons != 0).then_some(owner);
        self.submit(next, report, now)
    }

    // A plain edge consults screen only to validate an existing absolute
    // target. Preserve the check even if a different device owns the drag.
    #[allow(dead_code)]
    pub(super) fn needs_screen(&self, event: &Event) -> bool {
        match event {
            Event::PointerTo { .. } | Event::ButtonAt { .. } => true,
            Event::Button { .. } => matches!(self.pointer, Pointer::Absolute(_)),
            _ => false,
        }
    }

    pub(super) fn send(&mut self, event: &Event, screen: Option<Screen>, now: Instant) -> Route {
        if self.expired(now) {
            return Route::Failed;
        }
        match *event {
            Event::PointerTo { x, y } => {
                self.select(Pointer::Native);
                let Some(s) = screen.filter(|_| self.owner != Some(Pointer::Native)) else {
                    return Route::Native;
                };
                let Some(pixel) = s.point(x, y) else {
                    return Route::Refuse;
                };
                self.pointer = Pointer::Absolute(s);
                let buttons = if self.owner == Some(Pointer::Relative) {
                    0
                } else {
                    self.held.buttons
                };
                self.submit(self.held, s.absolute(pixel, buttons), now)
            }
            Event::ButtonAt { x, y, button, down } => {
                self.button(button, down, Some((x, y)), screen, now)
            }
            Event::Button { button, down } => self.button(button, down, None, screen, now),
            Event::Key { usage, down } => self.key(usage, down, now),
            Event::PointerBy { dx, dy } => self.move_by(dx, dy, now),
            Event::Scroll { dx, dy } => self.scroll(dx, dy, now),
            Event::Display(index) => {
                if index == 0 && self.display == 0 {
                    return Route::Native;
                }
                self.display = index;
                self.select(Pointer::Native);
                Route::Native
            }
            Event::Text(_) | Event::Pen { .. } | Event::Touch { .. } | Event::Gamepad { .. } => {
                Route::Native
            }
        }
    }
}
