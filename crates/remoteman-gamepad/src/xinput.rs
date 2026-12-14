//! Windows' controllers: XInput (`XInputGetState`, which needs no window or focus of its own),
//! asked 250 times a second while they are a computer's, so that a state goes within a few
//! milliseconds of a change whatever the interface is doing; once a second otherwise, to say
//! when one comes or goes.

use std::time::{Duration, Instant};

use windows::Win32::UI::Input::XboxController::{XINPUT_GAMEPAD, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState, XInputSetState};

use crate::pads::{Change, POLL, Source};
use crate::{PADS, State, stick};

/// A slot with nothing in it is looked at this often: asking is slow on some systems.
const EMPTY_SLOT: Duration = Duration::from_secs(1);

/// XInput's state as the wire's: the buttons are the same bits, the sticks already up positive.
pub fn state(p: &XINPUT_GAMEPAD) -> State {
    let f = |v: i16| (v as f32 / 32767.0).clamp(-1.0, 1.0);
    let (left_x, left_y) = stick(f(p.sThumbLX), f(p.sThumbLY));
    let (right_x, right_y) = stick(f(p.sThumbRX), f(p.sThumbRY));
    State { buttons: p.wButtons.0, left_trigger: p.bLeftTrigger as f32 / 255.0, right_trigger: p.bRightTrigger as f32 / 255.0, left_x, left_y, right_x, right_y }
}

#[derive(Clone, Copy, Default)]
struct Slot {
    /// Whether the last look found a controller, and when that look was.
    present: bool,
    looked: Option<Instant>,
    rumble: (u8, u8),
}

#[derive(Default)]
pub(crate) struct XInput {
    slots: [Slot; PADS],
}

impl Source for XInput {
    fn wait(&mut self, active: bool, _until: Option<Duration>) -> Vec<Change> {
        std::thread::park_timeout(if active { POLL } else { EMPTY_SLOT });
        let now = Instant::now();
        let mut out = Vec::new();
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if !slot.present && slot.looked.is_some_and(|t| now.duration_since(t) < EMPTY_SLOT) {
                continue;
            }
            let mut s = XINPUT_STATE::default();
            // SAFETY: a slot number and a state to fill.
            let ok = unsafe { XInputGetState(i as u32, &mut s) } == 0;
            slot.looked = Some(now);
            match (slot.present, ok) {
                (false, true) => {
                    slot.rumble = (0, 0);
                    out.push(Change::Found(i as u32, format!("XInput controller {}", i + 1)));
                }
                (true, false) => {
                    slot.rumble = (0, 0);
                    out.push(Change::Gone(i as u32));
                }
                _ => {}
            }
            slot.present = ok;
            if ok {
                out.push(Change::State(i as u32, state(&s.Gamepad)));
            }
        }
        out
    }

    fn rumble(&mut self, key: u32, large: u8, small: u8) {
        let Some(slot) = self.slots.get_mut(key as usize) else { return };
        if !slot.present || slot.rumble == (large, small) {
            return;
        }
        slot.rumble = (large, small);
        let vib = XINPUT_VIBRATION { wLeftMotorSpeed: (large as u16) * 257, wRightMotorSpeed: (small as u16) * 257 };
        // SAFETY: `key` is a valid 0..4 XInput slot and `vib` points to initialized vibration values.
        unsafe { XInputSetState(key, &vib) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xinput_states_become_wire_states() {
        let mut g = XINPUT_GAMEPAD::default();
        assert!(state(&g).neutral());
        g.wButtons.0 = 0x1000;
        g.bLeftTrigger = 255;
        g.sThumbLX = -32768;
        g.sThumbRY = 1000;
        let s = state(&g);
        assert_eq!((s.buttons, s.left_trigger, s.left_x, s.right_x, s.right_y), (0x1000, 1.0, -1.0, 0.0, 0.0));
        assert!(!s.neutral());
        assert_eq!(s.event(1), crate::Event::Gamepad { pad: 1, flags: 1, buttons: 0x1000, left_trigger: 1.0, right_trigger: 0.0, left_x: -1.0, left_y: 0.0, right_x: 0.0, right_y: 0.0 });
    }
}
