// The lab only uses the version probe and the timed report path.
#[allow(dead_code)]
mod regular {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) enum Protocol {
        V2,
        V3,
        V4,
    }
}

#[allow(dead_code)]
#[path = "../../src/hid/device.rs"]
mod transport;

use super::{Lab, local, qpc};
use crate::plan::{A, B, Call, Held, Mode, Packet, Screen, Step};
use anyhow::{Context, Result, ensure};
use std::io::Write;
use transport::Device;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub(super) fn open_device() -> Result<Device> {
    Device::open()
}

pub(super) struct Trial<'a> {
    lab: &'a Lab,
    device: Option<Device>,
    held: Held,
}

impl<'a> Trial<'a> {
    pub fn new(lab: &'a Lab) -> Result<Self> {
        let device = if lab.mode == Mode::Hid {
            Some(open_device()?)
        } else {
            None
        };
        Ok(Self {
            lab,
            device,
            held: Held::default(),
        })
    }

    pub fn submit(&mut self, step: Step) -> Result<Call> {
        if self.lab.mode == Mode::Hid {
            let device = self.device.as_mut().context("missing HID handle")?;
            let report = self.lab.screen.report(step, self.held);
            let (submit, returned, complete) =
                device.submit_timed(report, || self.lab.guard(step, self.held), qpc)?;
            self.held.apply(step);
            return Ok(Call {
                submit,
                returned,
                complete,
            });
        }
        self.send_input(step, false)
    }

    fn send_input(&mut self, step: Step, cleanup: bool) -> Result<Call> {
        // The single HID trial and all HID error paths stay on the device.
        ensure!(
            !crate::VIEWER_TRIAL || (crate::VIEWER_COMPARISON && self.lab.mode == Mode::Array),
            "unexpected SendInput call"
        );
        let packet = self
            .lab
            .mode
            .packet(step, cleanup)
            .context("invalid SendInput request")?;
        let screen = self.lab.screen;
        let single = input(screen, packet, step);
        let pair;
        let inputs = if let Packet::Array { motion } = packet {
            pair = [input(screen, Packet::Single, motion), single];
            &pair[..]
        } else {
            std::slice::from_ref(&single)
        };
        let submit = if cleanup {
            // Never make returning owned controls to neutral depend on QPC.
            ensure!(
                matches!(step, Step::Release | Step::ShiftUp) && local(self.lab.session),
                "console changed"
            );
            0
        } else {
            self.lab.guard(step, self.held)?;
            qpc()?
        };
        // SAFETY: one or two initialized INPUTs, live through the call.
        let count = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) } as usize;
        let returned = if cleanup { Ok(0) } else { qpc() };
        ensure!(
            count == inputs.len(),
            "SendInput accepted {count}/{} for {step:?}",
            inputs.len()
        );
        // Record ownership before propagating a failed post-call sample.
        self.held.apply(step);
        let returned = returned?;
        Ok(Call {
            submit,
            returned,
            complete: returned,
        })
    }
}

impl Drop for Trial<'_> {
    fn drop(&mut self) {
        // Closing the only handle releases accepted buttons without moving
        // the pointer. A timed-out report may still be in flight.
        if self.lab.mode == Mode::Hid {
            drop(self.device.take());
            return;
        }
        let mut failed = false;
        for release in self.held.releases() {
            failed |= self.send_input(release, true).is_err();
        }
        if failed {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: neutral state unconfirmed. Check left mouse and Shift."
            );
        }
    }
}

fn input(screen: Screen, packet: Packet, step: Step) -> INPUT {
    use Step::*;
    if matches!(step, ShiftDown | ShiftUp) {
        let mut flags = KEYEVENTF_SCANCODE;
        if step == ShiftUp {
            flags |= KEYEVENTF_KEYUP;
        }
        let ki = KEYBDINPUT {
            wScan: 0x2a,
            dwFlags: flags,
            ..Default::default()
        };
        return INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        };
    }
    let absolute = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    let (position, flags) = match (step, packet) {
        (Position, _) => (Some(A), absolute),
        (Drag, _) => (Some(B), absolute),
        (Press, Packet::Combined { at }) => (Some(at), absolute | MOUSEEVENTF_LEFTDOWN),
        (Release, Packet::Combined { at }) => (Some(at), absolute | MOUSEEVENTF_LEFTUP),
        (Press, _) => (None, MOUSEEVENTF_LEFTDOWN),
        (Release, _) => (None, MOUSEEVENTF_LEFTUP),
        _ => unreachable!(),
    };
    let (dx, dy) = position.map_or((0, 0), |p| screen.absolute(p));
    let mi = MOUSEINPUT {
        dx,
        dy,
        dwFlags: flags,
        ..Default::default()
    };
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    }
}
