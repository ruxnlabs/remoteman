//! Virtual Xbox 360 game controllers + `FF_RUMBLE` feedback via Linux `uinput`.
//!
//! Each connected viewer pad (`0..=3`) creates a kernel `uinput` device styled after a wired Xbox
//! 360 controller (`045e:028e`, `ABS_X/Y/RX/RY` down/right positive, `ABS_Z/RZ` triggers,
//! `ABS_HAT0X/Y` D-pad). Force-feedback uploads and playback events from Linux games (`EV_UINPUT`
//! `UI_FF_UPLOAD`/`ERASE` + `EV_FF`) are forwarded to the viewer through [`RumbleSink`].

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use remoteman_core::Event;

pub type RumbleSink = Arc<dyn Fn(u8, u8, u8) + Send + Sync>;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_FF: u16 = 0x15;
const EV_UINPUT: u16 = 0x0101;
const SYN_REPORT: u16 = 0x00;
const FF_RUMBLE: u16 = 0x50;
const UI_FF_UPLOAD: u16 = 1;
const UI_FF_ERASE: u16 = 2;

const BUS_USB: u16 = 0x03;
const XBOX_VENDOR: u16 = 0x045e;
const XBOX_PRODUCT: u16 = 0x028e;
const XBOX_VERSION: u16 = 0x0110;

const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;
const UI_SET_FFBIT: libc::c_ulong = 0x4004_556b;
const UI_BEGIN_FF_UPLOAD: libc::c_ulong = 0xc068_55c8;
const UI_END_FF_UPLOAD: libc::c_ulong = 0x4068_55c9;
const UI_BEGIN_FF_ERASE: libc::c_ulong = 0xc00c_55ca;
const UI_END_FF_ERASE: libc::c_ulong = 0x400c_55cb;

const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

const BUTTONS: [(u16, u16); 11] = [
    (0x1000, BTN_SOUTH),
    (0x2000, BTN_EAST),
    (0x4000, BTN_NORTH), // Xbox X -> BTN_NORTH
    (0x8000, BTN_WEST),  // Xbox Y -> BTN_WEST
    (0x0100, BTN_TL),
    (0x0200, BTN_TR),
    (0x0020, BTN_SELECT),
    (0x0010, BTN_START),
    (0x0400, BTN_MODE),
    (0x0040, BTN_THUMBL),
    (0x0080, BTN_THUMBR),
];

#[repr(C)]
struct UinputSetup {
    id: libc::input_id,
    name: [libc::c_char; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    _pad: u16,
    absinfo: libc::input_absinfo,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfTrigger {
    button: u16,
    interval: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfReplay {
    length: u16,
    delay: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfRumble {
    strong_magnitude: u16,
    weak_magnitude: u16,
    _pad: [u8; 28],
}

impl Default for FfRumble {
    fn default() -> Self {
        Self { strong_magnitude: 0, weak_magnitude: 0, _pad: [0; 28] }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfEffect {
    type_: u16,
    id: i16,
    direction: u16,
    trigger: FfTrigger,
    replay: FfReplay,
    _align: u16,
    rumble: FfRumble,
}

#[repr(C)]
struct UinputFfUpload {
    request_id: u32,
    retval: i32,
    effect: FfEffect,
    old: FfEffect,
}

#[repr(C)]
#[derive(Default)]
struct UinputFfErase {
    request_id: u32,
    retval: i32,
    effect_id: u32,
}

/// Whether `/dev/uinput` can be opened read-write to emulate virtual Xbox 360 controllers.
pub fn available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| match OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open("/dev/uinput") {
        Ok(_) => {
            tracing::info!("/dev/uinput available: virtual Xbox 360 game controllers + rumble enabled");
            true
        }
        Err(e) => {
            tracing::info!("/dev/uinput not writable ({e}); `gamepad` is not offered");
            false
        }
    })
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Report {
    buttons: u16,
    lt: i32,
    rt: i32,
    lx: i32,
    ly: i32,
    rx: i32,
    ry: i32,
    hat_x: i32,
    hat_y: i32,
}

fn stick_i32(v: f32) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i32
}

fn trigger_i32(v: f32) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as i32
}

fn encode_report(buttons: u16, lt: f32, rt: f32, lx: f32, ly: f32, rx: f32, ry: f32) -> Report {
    let hat_x = match (buttons & 0x0004 != 0, buttons & 0x0008 != 0) {
        (true, false) => -1,
        (false, true) => 1,
        _ => 0,
    };
    let hat_y = match (buttons & 0x0001 != 0, buttons & 0x0002 != 0) {
        (true, false) => -1,
        (false, true) => 1,
        _ => 0,
    };
    // Wire sticks are up positive; Linux evdev sticks are down positive.
    Report {
        buttons,
        lt: trigger_i32(lt),
        rt: trigger_i32(rt),
        lx: stick_i32(lx),
        ly: stick_i32(-ly),
        rx: stick_i32(rx),
        ry: stick_i32(-ry),
        hat_x,
        hat_y,
    }
}

fn ev(type_: u16, code: u16, value: i32) -> libc::input_event {
    libc::input_event { time: libc::timeval { tv_sec: 0, tv_usec: 0 }, type_, code, value }
}

fn set_bit(fd: &File, req: libc::c_ulong, bit: u16) -> std::io::Result<()> {
    // SAFETY: `req` is one of `UI_SET_*BIT` taking a `c_int` bit value.
    if unsafe { libc::ioctl(fd.as_raw_fd(), req as _, bit as libc::c_int) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn abs_setup(fd: &File, code: u16, minimum: i32, maximum: i32, fuzz: i32, flat: i32) -> std::io::Result<()> {
    set_bit(fd, UI_SET_ABSBIT, code)?;
    let setup = UinputAbsSetup { code, _pad: 0, absinfo: libc::input_absinfo { value: 0, minimum, maximum, fuzz, flat, resolution: 0 } };
    // SAFETY: `setup` matches Linux `struct uinput_abs_setup`.
    if unsafe { libc::ioctl(fd.as_raw_fd(), UI_ABS_SETUP as _, &setup as *const UinputAbsSetup) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

struct UinputPad {
    file: File,
    stop: Arc<AtomicBool>,
    wake: OwnedFd,
    listener: Option<std::thread::JoinHandle<()>>,
    last: Option<Report>,
}

impl UinputPad {
    fn create(pad: u8, rumble: Option<RumbleSink>) -> std::io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open("/dev/uinput")?;
        set_bit(&file, UI_SET_EVBIT, EV_KEY)?;
        set_bit(&file, UI_SET_EVBIT, EV_ABS)?;
        set_bit(&file, UI_SET_EVBIT, EV_FF)?;
        set_bit(&file, UI_SET_FFBIT, FF_RUMBLE)?;
        for &(_, code) in &BUTTONS {
            set_bit(&file, UI_SET_KEYBIT, code)?;
        }
        abs_setup(&file, ABS_X, -32768, 32767, 16, 128)?;
        abs_setup(&file, ABS_Y, -32768, 32767, 16, 128)?;
        abs_setup(&file, ABS_RX, -32768, 32767, 16, 128)?;
        abs_setup(&file, ABS_RY, -32768, 32767, 16, 128)?;
        abs_setup(&file, ABS_Z, 0, 255, 0, 0)?;
        abs_setup(&file, ABS_RZ, 0, 255, 0, 0)?;
        abs_setup(&file, ABS_HAT0X, -1, 1, 0, 0)?;
        abs_setup(&file, ABS_HAT0Y, -1, 1, 0, 0)?;

        let mut setup = UinputSetup {
            id: libc::input_id { bustype: BUS_USB, vendor: XBOX_VENDOR, product: XBOX_PRODUCT, version: XBOX_VERSION },
            name: [0; 80],
            ff_effects_max: 16,
        };
        let label = b"Microsoft X-Box 360 pad";
        for (dst, &b) in setup.name.iter_mut().zip(label) {
            *dst = b as libc::c_char;
        }
        // SAFETY: `setup` matches Linux `struct uinput_setup`.
        if unsafe { libc::ioctl(file.as_raw_fd(), UI_DEV_SETUP as _, &setup as *const UinputSetup) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: creating the configured uinput device.
        if unsafe { libc::ioctl(file.as_raw_fd(), UI_DEV_CREATE as _) } < 0 {
            return Err(std::io::Error::last_os_error());
        }

        // SAFETY: plain eventfd creation.
        let wake_raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake_raw < 0 {
            let err = std::io::Error::last_os_error();
            // SAFETY: destroy device created above before returning error.
            unsafe { libc::ioctl(file.as_raw_fd(), UI_DEV_DESTROY as _) };
            return Err(err);
        }
        // SAFETY: newly allocated descriptor owned here.
        let wake = unsafe { OwnedFd::from_raw_fd(wake_raw) };
        let wake_rd = wake.try_clone()?;
        let dev_rd = file.try_clone()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let listener = std::thread::Builder::new()
            .name(format!("uinput-ff-{pad}"))
            .spawn(move || listen_ff(pad, dev_rd, wake_rd, stop2, rumble))
            .ok();

        Ok(Self { file, stop, wake, listener, last: None })
    }

    fn submit(&mut self, next: Report) -> std::io::Result<()> {
        if self.last == Some(next) {
            return Ok(());
        }
        let mut events = Vec::with_capacity(20);
        for &(mask, code) in &BUTTONS {
            let down = next.buttons & mask != 0;
            if self.last.is_none_or(|prev| (prev.buttons & mask != 0) != down) {
                events.push(ev(EV_KEY, code, down as i32));
            }
        }
        let axes = [
            (ABS_Z, next.lt, self.last.map(|p| p.lt)),
            (ABS_RZ, next.rt, self.last.map(|p| p.rt)),
            (ABS_X, next.lx, self.last.map(|p| p.lx)),
            (ABS_Y, next.ly, self.last.map(|p| p.ly)),
            (ABS_RX, next.rx, self.last.map(|p| p.rx)),
            (ABS_RY, next.ry, self.last.map(|p| p.ry)),
            (ABS_HAT0X, next.hat_x, self.last.map(|p| p.hat_x)),
            (ABS_HAT0Y, next.hat_y, self.last.map(|p| p.hat_y)),
        ];
        for (code, val, prev) in axes {
            if prev != Some(val) {
                events.push(ev(EV_ABS, code, val));
            }
        }
        if !events.is_empty() {
            events.push(ev(EV_SYN, SYN_REPORT, 0));
            let bytes = std::mem::size_of_val(events.as_slice());
            // SAFETY: `events` is contiguous initialized `libc::input_event` structs.
            let n = unsafe { libc::write(self.file.as_raw_fd(), events.as_ptr() as *const libc::c_void, bytes) };
            if n < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        self.last = Some(next);
        Ok(())
    }
}

impl Drop for UinputPad {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // SAFETY: waking eventfd with 8-byte increment.
        unsafe { libc::write(self.wake.as_raw_fd(), &1u64 as *const u64 as *const libc::c_void, 8) };
        if let Some(t) = self.listener.take() {
            let _ = t.join();
        }
        // SAFETY: destroy the virtual controller cleanly on unplug/drop.
        unsafe { libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _) };
    }
}

fn listen_ff(pad: u8, dev: File, wake: OwnedFd, stop: Arc<AtomicBool>, rumble: Option<RumbleSink>) {
    let mut effects: HashMap<u16, (u8, u8)> = HashMap::new();
    let mut playing: Option<u16> = None;
    let mut last_sent = (0u8, 0u8);
    let mut emit = |large: u8, small: u8| {
        if last_sent != (large, small) {
            last_sent = (large, small);
            if let Some(cb) = &rumble {
                cb(pad, large, small);
            }
        }
    };

    while !stop.load(Ordering::Relaxed) {
        let mut fds = [
            libc::pollfd { fd: dev.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: two valid pollfds for the lifetime of this thread.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } <= 0 {
            continue;
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // SAFETY: zero-initialized array of `libc::input_event`.
        let mut buf: [libc::input_event; 16] = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: reading initialized stack buffer from non-blocking uinput fd.
            let n = unsafe { libc::read(dev.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, std::mem::size_of_val(&buf)) };
            if n <= 0 {
                break;
            }
            for e in &buf[..n as usize / size_of::<libc::input_event>()] {
                match (e.type_, e.code) {
                    (EV_UINPUT, UI_FF_UPLOAD) => {
                        let mut up = UinputFfUpload { request_id: e.value as u32, retval: 0, effect: FfEffect::default(), old: FfEffect::default() };
                        // SAFETY: `up` matches Linux `struct uinput_ff_upload`.
                        if unsafe { libc::ioctl(dev.as_raw_fd(), UI_BEGIN_FF_UPLOAD as _, &mut up as *mut UinputFfUpload) } >= 0 {
                            up.retval = 0;
                            let vals = if up.effect.type_ == FF_RUMBLE {
                                ((up.effect.rumble.strong_magnitude >> 8) as u8, (up.effect.rumble.weak_magnitude >> 8) as u8)
                            } else {
                                (0, 0)
                            };
                            let id = up.effect.id as u16;
                            effects.insert(id, vals);
                            // Updating an active effect updates motors immediately.
                            if playing == Some(id) {
                                emit(vals.0, vals.1);
                            }
                            // SAFETY: closing the kernel FF upload transaction.
                            unsafe { libc::ioctl(dev.as_raw_fd(), UI_END_FF_UPLOAD as _, &mut up as *mut UinputFfUpload) };
                        }
                    }
                    (EV_UINPUT, UI_FF_ERASE) => {
                        let mut erase = UinputFfErase { request_id: e.value as u32, retval: 0, effect_id: 0 };
                        // SAFETY: `erase` matches Linux `struct uinput_ff_erase`.
                        if unsafe { libc::ioctl(dev.as_raw_fd(), UI_BEGIN_FF_ERASE as _, &mut erase as *mut UinputFfErase) } >= 0 {
                            erase.retval = 0;
                            let id = erase.effect_id as u16;
                            effects.remove(&id);
                            if playing == Some(id) {
                                playing = None;
                                emit(0, 0);
                            }
                            // SAFETY: closing the kernel FF erase transaction.
                            unsafe { libc::ioctl(dev.as_raw_fd(), UI_END_FF_ERASE as _, &mut erase as *mut UinputFfErase) };
                        }
                    }
                    (EV_FF, id) => {
                        if e.value > 0 {
                            playing = Some(id);
                            let (large, small) = effects.get(&id).copied().unwrap_or((0, 0));
                            emit(large, small);
                        } else if playing == Some(id) {
                            playing = None;
                            emit(0, 0);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    emit(0, 0);
}

#[derive(Default)]
pub struct HostGamepad {
    targets: [Option<UinputPad>; 4],
    rumble: Option<RumbleSink>,
    said_failed: bool,
}

impl HostGamepad {
    pub fn with_rumble(rumble: Option<RumbleSink>) -> Self {
        Self { rumble, ..Default::default() }
    }

    pub fn inject(&mut self, event: &Event) {
        let Event::Gamepad { pad, flags, buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } = *event else { return };
        let Some(slot) = self.targets.get_mut(pad as usize) else { return };
        if flags & 1 == 0 {
            *slot = None;
            return;
        }
        if slot.is_none() {
            if !available() {
                return;
            }
            match UinputPad::create(pad, self.rumble.clone()) {
                Ok(p) => *slot = Some(p),
                Err(e) => {
                    if !self.said_failed {
                        self.said_failed = true;
                        tracing::warn!("couldn't create uinput virtual Xbox 360 controller {pad}: {e}. Said once.");
                    }
                    return;
                }
            }
        }
        if let Some(target) = slot {
            let report = encode_report(buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y);
            if let Err(e) = target.submit(report)
                && !self.said_failed
            {
                self.said_failed = true;
                tracing::warn!("uinput didn't accept controller {pad} state: {e}. Said once.");
            }
        }
    }

    pub fn release(&mut self) {
        for slot in &mut self.targets {
            *slot = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uinput_ffi_layouts_match_linux_uapi() {
        assert_eq!(size_of::<UinputSetup>(), 92);
        assert_eq!(size_of::<UinputAbsSetup>(), 28);
        assert_eq!(size_of::<FfEffect>(), 48);
        assert_eq!(size_of::<UinputFfUpload>(), 104);
        assert_eq!(std::mem::offset_of!(UinputFfUpload, effect), 8);
        assert_eq!(std::mem::offset_of!(UinputFfUpload, old), 56);
        assert_eq!(size_of::<UinputFfErase>(), 12);
        assert_eq!(std::mem::offset_of!(UinputFfErase, effect_id), 8);
    }

    #[test]
    fn xbox_encoding_inverts_y_axes_and_clamps() {
        let r = encode_report(0x1400 | 0x0001 | 0x0004, 0.5, 1.5, -1.5, 1.0, 0.5, -0.5);
        assert_eq!(r.hat_x, -1);
        assert_eq!(r.hat_y, -1);
        assert_eq!(r.lt, 128);
        assert_eq!(r.rt, 255);
        assert_eq!(r.lx, -32767);
        assert_eq!(r.ly, -32767);
        assert_eq!(r.ry, 16384);
    }
}
