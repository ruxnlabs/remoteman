//! Aggregate only the left button, Shift and the first distinct held move
//! per drag. The packed client point lives only until movement or release.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Origin {
    Hardware,
    Injected,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sources {
    pub hardware: u32,
    pub injected: u32,
    pub unknown: u32,
}

impl Sources {
    fn add(&mut self, origin: Origin) {
        match origin {
            Origin::Hardware => self.hardware += 1,
            Origin::Injected => self.injected += 1,
            Origin::Unknown => self.unknown += 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Press {
    Plain,
    Drag(u32),
    Moved,
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Trial {
    pub button_down: u32,
    pub button_up: u32,
    pub shift_down: u32,
    pub shift_up: u32,
    pub shift_at_press: u32,
    pub shift_at_release: u32,
    pub clicks: u32,
    pub drag_moved: bool,
    pub buttons: Sources,
    pub shifts: Sources,
    pub drags: Sources,
    press: Option<Press>,
    shift: bool,
    unpaired: bool,
    drag_released: bool,
}

impl Trial {
    pub fn shift(&mut self, down: bool, repeat: bool, source: Origin) {
        if down && repeat {
            return;
        }
        self.shifts.add(source);
        self.unpaired |= self.shift == down;
        self.shift = down;
        if down {
            self.shift_down += 1;
            self.drag_released = false;
        } else {
            self.shift_up += 1;
        }
        // Shift must remain down from before the press through release.
        if self.press.is_some() {
            self.press = Some(Press::Other);
        }
    }

    pub fn button(&mut self, down: bool, shifted: bool, point: u32, source: Origin) {
        self.buttons.add(source);
        if down {
            self.button_down += 1;
            self.shift_at_press += u32::from(shifted);
            self.unpaired |= self.press.is_some();
            self.drag_released = false;
            self.press = Some(match (self.shift, shifted) {
                (false, false) => Press::Plain,
                (true, true) => Press::Drag(point),
                _ => Press::Other,
            });
        } else {
            self.button_up += 1;
            self.shift_at_release += u32::from(shifted);
            match self.press.take() {
                Some(Press::Plain) if !shifted => self.clicks += 1,
                Some(Press::Moved) if shifted && self.clicks >= 2 => self.drag_released = true,
                None => self.unpaired = true,
                _ => {}
            }
        }
    }

    pub fn motion(&mut self, point: u32, left: bool, shifted: bool, source: Origin) {
        if let Some(Press::Drag(start)) = self.press
            && left
            && shifted
            && start != point
        {
            self.press = Some(Press::Moved);
            self.drag_moved = true;
            self.drags.add(source);
        }
    }

    pub fn released(&self) -> bool {
        !self.unpaired && self.press.is_none() && !self.shift
    }

    pub fn awaiting_release(&self) -> bool {
        self.shift && (self.press == Some(Press::Moved) || self.drag_released)
    }

    pub fn complete(&self) -> bool {
        self.drag_released && self.released()
    }
}

#[cfg(test)]
mod tests {
    use super::{Origin::*, Trial};

    fn clicks(count: usize) -> Trial {
        let mut t = Trial::default();
        for _ in 0..count {
            t.button(true, false, 1, Hardware);
            t.button(false, false, 1, Hardware);
        }
        t
    }

    #[test]
    fn two_clicks_drag_then_both_releases_with_independent_sources() {
        let mut t = clicks(2);
        t.shift(true, false, Injected);
        t.shift(true, true, Injected);
        t.button(true, true, 10, Hardware);
        t.motion(10, true, true, Hardware);
        t.motion(11, true, false, Hardware);
        t.motion(11, false, true, Hardware);
        assert!(!t.drag_moved);
        t.motion(11, true, true, Unknown);
        t.motion(12, true, true, Hardware);
        assert!(t.drag_moved && !t.released() && t.awaiting_release());
        t.button(false, true, 12, Hardware);
        assert!(!t.complete() && t.awaiting_release());
        t.shift(false, false, Injected);
        assert!(t.complete() && !t.awaiting_release());
        assert_eq!((t.button_down, t.button_up, t.clicks), (3, 3, 2));
        assert_eq!((t.shift_down, t.shift_up), (1, 1));
        assert_eq!((t.shift_at_press, t.shift_at_release), (1, 1));
        assert_eq!(
            (
                t.buttons.hardware,
                t.shifts.injected,
                t.drags.unknown,
                t.drags.hardware
            ),
            (6, 2, 1, 0)
        );
    }

    #[test]
    fn unpaired_edges_cannot_pass_even_when_totals_balance() {
        let mut t = clicks(2);
        t.button(false, false, 1, Unknown);
        t.button(true, false, 1, Unknown);
        t.button(true, false, 1, Unknown);
        t.button(false, false, 1, Unknown);
        t.shift(true, false, Hardware);
        t.button(true, true, 1, Hardware);
        t.motion(2, true, true, Hardware);
        t.button(false, true, 2, Hardware);
        t.shift(false, false, Hardware);
        assert_eq!(t.button_down, t.button_up);
        assert!(!t.released() && !t.complete());
    }

    #[test]
    fn no_success_from_counts_alone_or_an_interrupted_drag() {
        for (pairs, press, moved, release, early_up) in [
            (1, true, true, true, false),
            (2, false, true, true, false),
            (2, true, false, true, false),
            (2, true, true, false, false),
            (2, true, true, true, true),
        ] {
            let mut t = clicks(pairs);
            t.shift(true, false, Hardware);
            t.button(true, press, 1, Hardware);
            if moved {
                t.motion(2, true, true, Hardware);
            }
            if early_up {
                t.shift(false, false, Hardware);
            }
            t.button(false, release, 2, Hardware);
            if !early_up {
                t.shift(false, false, Hardware);
            }
            assert!(t.released() && !t.complete());
        }
    }
}
