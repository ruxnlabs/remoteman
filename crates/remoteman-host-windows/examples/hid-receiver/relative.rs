//! Foreground Raw Input. Keep only counters and button state for one
//! collection. The opaque device handle never leaves the receiver.

#[derive(Clone, Copy, Default)]
pub struct Mouse {
    pub absolute: bool,
    pub x: i32,
    pub y: i32,
    pub buttons: u16,
    pub wheel: i16,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Trial {
    device: usize,
    ignored: usize,
    pub caps_unavailable: bool,
    pub other_relative: u32,
    pub other_absolute: u32,
    pub relative_moves: u32,
    pub absolute_packets: u32,
    pub left: u32,
    pub right: u32,
    pub up: u32,
    pub down: u32,
    pub wheel_up: u32,
    pub wheel_down: u32,
    pub button_down: [u32; 5],
    pub button_up: [u32; 5],
    pub click_before_motion: bool,
    pub clicks: u32,
    pub drags: u32,
    held: u16,
    dragging: bool,
    unpaired: bool,
}

impl Trial {
    pub fn matched(&self) -> bool {
        self.device != 0
    }

    pub fn device_changed(&mut self, device: usize) -> bool {
        self.ignored = 0;
        self.matched() && self.device == device
    }

    pub fn record(&mut self, device: usize, probe: impl FnOnce() -> Option<bool>, m: Mouse) {
        // Lock to the first matching collection. Do not query capabilities
        // again on every move, even for an unrelated active mouse.
        if !self.matched() && device != 0 && device != self.ignored {
            match probe() {
                Some(true) => self.device = device,
                result => {
                    self.ignored = device;
                    self.caps_unavailable |= result.is_none();
                }
            }
        }
        let moved = m.x != 0 || m.y != 0;
        if !self.matched() || device != self.device {
            self.other_absolute += u32::from(m.absolute);
            self.other_relative += u32::from(!m.absolute && moved);
            return;
        }
        if m.absolute {
            // Even (0,0) is an absolute position.
            self.absolute_packets += 1;
            return;
        }
        if moved {
            self.relative_moves += 1;
            self.left += u32::from(m.x < 0);
            self.right += u32::from(m.x > 0);
            self.up += u32::from(m.y < 0);
            self.down += u32::from(m.y > 0);
            // Only a move strictly between left-button edges proves a drag.
            self.dragging |= self.held & 1 != 0 && m.buttons & 3 == 0;
        }
        self.wheel_up += u32::from(m.wheel > 0);
        self.wheel_down += u32::from(m.wheel < 0);
        for i in 0..5 {
            // RI_MOUSE_BUTTON_n_DOWN / UP occupy consecutive bit pairs.
            let edges = (m.buttons >> (2 * i)) & 3;
            if edges == 0 {
                continue;
            }
            let mask = 1 << i;
            let held = self.held & mask != 0;
            self.button_down[i] += u32::from(edges & 1 != 0);
            self.button_up[i] += u32::from(edges & 2 != 0);
            if edges == 3 || held == (edges == 1) {
                self.unpaired = true;
            } else if held {
                self.held &= !mask;
                if i == 0 {
                    // A first movement would select the same mouse even
                    // without the capture hint. Require both left edges on
                    // this device before any movement, including this packet.
                    self.click_before_motion |= self.relative_moves == 0
                        && self.button_down == [1, 0, 0, 0, 0]
                        && m.buttons & 0x3ff == 2;
                    self.drags += u32::from(self.dragging);
                    self.clicks += u32::from(!self.dragging);
                    self.dragging = false;
                }
            } else {
                self.held |= mask;
            }
        }
    }

    pub fn failure(&self) -> Option<&'static str> {
        if self.absolute_packets != 0 {
            Some("absolute")
        } else if self.unpaired {
            Some("unpaired")
        } else if self.relative_moves != 0 && !self.click_before_motion {
            Some("motion_before_click")
        } else {
            None
        }
    }

    pub fn released(&self) -> bool {
        self.matched() && self.held == 0 && self.failure().is_none()
    }

    pub fn complete(&self) -> bool {
        self.released()
            && self.click_before_motion
            && self.drags > 0
            && self.left > 0
            && self.right > 0
            && self.up > 0
            && self.down > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(x: i32, y: i32, buttons: u16) -> Mouse {
        Mouse {
            x,
            y,
            buttons,
            ..Mouse::default()
        }
    }

    fn input(t: &mut Trial, x: i32, y: i32, buttons: u16) {
        t.record(1, || Some(true), mouse(x, y, buttons));
    }

    fn through_drag() -> Trial {
        let mut t = Trial::default();
        input(&mut t, 0, 0, 1);
        input(&mut t, 0, 0, 2);
        input(&mut t, -1, 1, 0);
        input(&mut t, 0, 0, 1);
        input(&mut t, 1, -1, 0);
        t
    }

    #[test]
    fn only_a_released_drag_and_a_distinct_click_on_one_mouse_pass() {
        let mut t = through_drag();
        assert!(!t.complete() && !t.released());
        t.record(2, || panic!(), mouse(0, 0, 2));
        assert!(!t.complete() && !t.released());
        input(&mut t, 0, 0, 2);
        assert!(t.click_before_motion && t.complete());
        assert_eq!((t.relative_moves, t.clicks, t.drags), (2, 1, 1));
        assert_eq!((t.left, t.right, t.up, t.down), (1, 1, 1, 1));
        assert!(!t.device_changed(2));
        assert!(t.device_changed(1));
    }

    #[test]
    fn a_later_click_cannot_repair_motion_before_or_on_the_first_release() {
        for early in 0..4 {
            let mut t = Trial::default();
            for (i, buttons) in [0, 1, 0, 2].into_iter().enumerate() {
                input(&mut t, i32::from(i == early), 0, buttons);
            }
            input(&mut t, 0, 0, 1);
            input(&mut t, 0, 0, 2);
            input(&mut t, 0, 0, 1);
            input(&mut t, 1, 1, 0);
            input(&mut t, -1, -1, 0);
            input(&mut t, 0, 0, 2);
            assert!(t.clicks > 0 && t.drags > 0);
            assert!(!t.click_before_motion && !t.complete());
            assert_eq!(t.failure(), Some("motion_before_click"));
        }
    }

    #[test]
    fn the_stationary_click_must_come_from_the_report_four_mouse() {
        let mut t = Trial::default();
        for buttons in [1, 2] {
            t.record(2, || Some(false), mouse(0, 0, buttons));
        }
        input(&mut t, 1, 0, 0);
        assert!(!t.click_before_motion);
        assert_eq!(t.failure(), Some("motion_before_click"));
    }

    #[test]
    fn null_unknown_and_unrelated_devices_cannot_supply_directions_or_clicks() {
        let mut t = Trial::default();
        for (device, caps) in [(0, Some(true)), (2, None), (3, Some(false))] {
            t.record(device, || caps, mouse(-1, 0, 1));
        }
        assert!(!t.matched() && t.caps_unavailable);
        input(&mut t, 0, 0, 0);
        let absolute = Mouse {
            absolute: true,
            ..Mouse::default()
        };
        t.record(2, || panic!(), absolute);
        assert_eq!((t.other_relative, t.other_absolute), (3, 1));
        assert_eq!((t.left, t.button_down[0], t.absolute_packets), (0, 0, 0));
        assert!(t.released());
        t.record(1, || panic!(), absolute);
        assert_eq!(t.failure(), Some("absolute"));
    }

    #[test]
    fn another_mouse_cannot_supply_a_missing_direction() {
        let mut t = Trial::default();
        input(&mut t, 0, 0, 1);
        input(&mut t, 0, 0, 2);
        input(&mut t, 1, 1, 1);
        input(&mut t, -1, 0, 0);
        input(&mut t, 0, 0, 2);
        t.record(2, || panic!(), mouse(0, -1, 0));
        assert!(!t.complete());
        input(&mut t, 0, -1, 0);
        assert!(t.complete());
    }

    #[test]
    fn wheel_and_button_packets_do_not_prove_a_drag_or_motion() {
        let mut t = Trial::default();
        input(&mut t, 1, 1, 1);
        for wheel in [120, -120] {
            let scroll = Mouse {
                wheel,
                ..Mouse::default()
            };
            t.record(1, || panic!(), scroll);
        }
        input(&mut t, -1, -1, 2);
        assert_eq!(
            (t.relative_moves, t.drags, t.wheel_up, t.wheel_down),
            (2, 0, 1, 1)
        );
        assert!(!t.complete());
    }

    #[test]
    fn all_five_buttons_need_paired_releases() {
        let mut t = through_drag();
        input(&mut t, 0, 0, 2 | 0x154);
        assert!(!t.released());
        input(&mut t, 0, 0, 0x2a8);
        assert!(t.complete());
        assert_eq!(t.button_down, [2, 1, 1, 1, 1]);
        assert_eq!(t.button_up, t.button_down);
        for edges in [2, 3, 1 << 9] {
            let mut invalid = t;
            input(&mut invalid, 0, 0, edges);
            assert!(!invalid.complete());
            assert_eq!(invalid.failure(), Some("unpaired"));
        }
    }
}
