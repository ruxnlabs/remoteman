//! Linux's controllers, read from evdev (`/dev/input/event*`) with nothing but libc: a device
//! with the gamepad's south button and a stick is a controller. The desktop's login gives the
//! person at the seat access to those (udev's `uaccess`), and to no keyboard or mouse; a device
//! that can't be opened is passed over. inotify on `/dev/input` says when one comes or goes.
//!
//! What a key or an axis means is `evdev.rs`'s business. A device's state is read whole when it
//! is opened and after the kernel says it dropped events, so nothing is taken for granted.

use std::collections::HashSet;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Arc;
use std::time::Duration;

use crate::evdev::{self, Layout, Reading};
use crate::pads::{Change, Source};

const DIR: &str = "/dev/input";
const KEY_BYTES: usize = 0x300 / 8;
const ABS_COUNT: usize = 0x40;
const FF_BYTES: usize = 0x80 / 8;
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const EVIOCSFF: libc::c_ulong = 0x4030_4580;
const EVIOCRMFF: libc::c_ulong = 0x4004_4581;

#[repr(C)]
struct FfTrigger {
    button: u16,
    interval: u16,
}

#[repr(C)]
struct FfReplay {
    length: u16,
    delay: u16,
}

#[repr(C)]
struct FfRumble {
    strong_magnitude: u16,
    weak_magnitude: u16,
    _pad: [u8; 28],
}

#[repr(C)]
struct FfEffect {
    type_: u16,
    id: i16,
    direction: u16,
    trigger: FfTrigger,
    replay: FfReplay,
    _align: u16,
    rumble: FfRumble,
}

/// `_IOR('E', nr, size)`, as <linux/input.h> builds its requests.
const fn request(nr: u32, size: usize) -> libc::c_ulong {
    ((2u32 << 30) | ((size as u32) << 16) | ((b'E' as u32) << 8) | nr) as libc::c_ulong
}

/// An ioctl that fills `into`; false if the device refused it.
fn ask<V: ?Sized>(file: &File, nr: u32, into: &mut V) -> bool {
    // SAFETY: the request carries the size of what `into` points at, and the kernel writes no more.
    unsafe { libc::ioctl(file.as_raw_fd(), request(nr, size_of_val(into)) as _, into as *mut V as *mut libc::c_void) >= 0 }
}

fn bit(bits: &[u8], n: u16) -> bool {
    bits.get(n as usize / 8).is_some_and(|b| b & (1 << (n % 8)) != 0)
}

struct Pad {
    number: u32,
    file: File,
    writable: bool,
    has_rumble: bool,
    ff_id: Option<i16>,
    last_rumble: (u8, u8),
    layout: Layout,
    /// Each axis's least and greatest value.
    ranges: [(i32, i32); ABS_COUNT],
    axes: Vec<u16>,
    reading: Reading,
}

impl Drop for Pad {
    fn drop(&mut self) {
        if self.writable
            && let Some(id) = self.ff_id.take()
        {
            self.write_ff(id, false);
            // SAFETY: `EVIOCRMFF` takes the uploaded effect ID by integer value on Linux evdev.
            unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCRMFF as _, id as libc::c_int) };
        }
    }
}

impl Pad {
    fn write_ff(&self, id: i16, play: bool) {
        // SAFETY: zeroed `timeval` + `EV_FF` event matches Linux `input_event` ABI.
        let ev = libc::input_event { time: libc::timeval { tv_sec: 0, tv_usec: 0 }, type_: EV_FF, code: id as u16, value: if play { 1 } else { 0 } };
        // SAFETY: `ev` is valid and initialized for `size_of::<libc::input_event>()` bytes.
        unsafe { libc::write(self.file.as_raw_fd(), &ev as *const libc::input_event as *const libc::c_void, size_of::<libc::input_event>()) };
    }

    fn rumble(&mut self, large: u8, small: u8) {
        if !self.writable || !self.has_rumble || self.last_rumble == (large, small) {
            return;
        }
        let active = large > 0 || small > 0;
        if !active {
            if let Some(id) = self.ff_id {
                self.write_ff(id, false);
            }
            self.last_rumble = (0, 0);
            return;
        }
        let mut eff = FfEffect {
            type_: FF_RUMBLE,
            id: self.ff_id.unwrap_or(-1),
            direction: 0,
            trigger: FfTrigger { button: 0, interval: 0 },
            replay: FfReplay { length: 0, delay: 0 },
            _align: 0,
            rumble: FfRumble { strong_magnitude: (large as u16) * 257, weak_magnitude: (small as u16) * 257, _pad: [0; 28] },
        };
        // SAFETY: `eff` is exact 48-byte Linux `struct ff_effect`.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCSFF as _, &mut eff as *mut FfEffect) } < 0 {
            return;
        }
        self.ff_id = Some(eff.id);
        self.write_ff(eff.id, true);
        self.last_rumble = (large, small);
    }

    /// The whole state, asked of the device.
    fn sync(&mut self) {
        self.reading = Reading::default();
        let mut keys = [0u8; KEY_BYTES];
        if ask(&self.file, 0x18, &mut keys[..]) {
            for code in (0..KEY_BYTES as u16 * 8).filter(|c| bit(&keys, *c)) {
                if let Some(control) = self.layout.key(code) {
                    self.reading.set(control, 1.0);
                }
            }
        }
        for code in self.axes.clone() {
            // SAFETY: plain integers; all zero is a value.
            let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
            if ask(&self.file, 0x40 + code as u32, &mut info) {
                self.ranges[code as usize] = (info.minimum, info.maximum);
                self.axis(code, info.value);
            }
        }
    }

    fn axis(&mut self, code: u16, value: i32) {
        if let (Some(control), Some((min, max))) = (self.layout.axis(code), self.ranges.get(code as usize)) {
            self.reading.set(control, control.fraction(value, *min, *max));
        }
    }

    /// Take what the device has to say; false if it is gone.
    fn read(&mut self) -> bool {
        // SAFETY: plain integers; all zero is a value.
        let mut events: [libc::input_event; 64] = unsafe { std::mem::zeroed() };
        let mut dropped = false;
        loop {
            // SAFETY: the buffer is as long as it is said to be.
            let n = unsafe { libc::read(self.file.as_raw_fd(), events.as_mut_ptr() as *mut libc::c_void, size_of_val(&events)) };
            if n < 0 {
                let again = matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN | libc::EINTR));
                if again && dropped {
                    self.sync();
                }
                return again;
            }
            if n == 0 {
                return false;
            }
            for e in &events[..n as usize / size_of::<libc::input_event>()] {
                match e.type_ {
                    evdev::EV_KEY => {
                        if let Some(control) = self.layout.key(e.code) {
                            self.reading.set(control, (e.value != 0) as u8 as f32);
                        }
                    }
                    evdev::EV_ABS => self.axis(e.code, e.value),
                    evdev::EV_SYN if e.code == evdev::SYN_DROPPED => dropped = true,
                    _ => {}
                }
            }
        }
    }
}

pub(crate) struct Evdev {
    notify: OwnedFd,
    wake: Arc<OwnedFd>,
    pads: Vec<Pad>,
    /// Devices that opened and aren't controllers, not to be opened again.
    others: HashSet<u32>,
    /// What was found before the first wait.
    found: Vec<Change>,
}

impl Evdev {
    pub fn open() -> Result<Self, String> {
        let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        // SAFETY: plain calls; each descriptor is owned from here on.
        let notify = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if notify < 0 {
            return Err(failed("inotify"));
        }
        // SAFETY: just made, and nothing else has it.
        let notify = unsafe { OwnedFd::from_raw_fd(notify) };
        let dir = std::ffi::CString::new(DIR).unwrap();
        // A device's node is there before the seat is given access to it: IN_ATTRIB is that.
        // SAFETY: a descriptor and a string that are both alive.
        if unsafe { libc::inotify_add_watch(notify.as_raw_fd(), dir.as_ptr(), libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_DELETE) } < 0 {
            return Err(failed(DIR));
        }
        // SAFETY: a plain call.
        let wake = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake < 0 {
            return Err(failed("eventfd"));
        }
        // SAFETY: just made, and nothing else has it.
        let wake = Arc::new(unsafe { OwnedFd::from_raw_fd(wake) });
        let mut me = Self { notify, wake, pads: Vec::new(), others: HashSet::new(), found: Vec::new() };
        let mut numbers: Vec<u32> = std::fs::read_dir(DIR).map_err(|e| format!("{DIR}: {e}"))?.flatten().filter_map(|e| number(e.file_name().to_str()?)).collect();
        numbers.sort_unstable();
        let mut found = Vec::new();
        for n in numbers {
            me.add(n, &mut found);
        }
        me.found = found;
        Ok(me)
    }

    /// Open `/dev/input/event<number>` if it isn't open, and keep it if it is a controller.
    fn add(&mut self, number: u32, out: &mut Vec<Change>) {
        if self.others.contains(&number) || self.pads.iter().any(|p| p.number == number) {
            return;
        }
        let path = format!("{DIR}/event{number}");
        let flags = libc::O_NONBLOCK | libc::O_CLOEXEC;
        let (file, writable) = match std::fs::OpenOptions::new().read(true).write(true).custom_flags(flags).open(&path) {
            Ok(f) => (f, true),
            Err(_) => match std::fs::OpenOptions::new().read(true).custom_flags(flags).open(&path) {
                Ok(f) => (f, false),
                Err(_) => return,
            },
        };
        let (mut keys, mut abs) = ([0u8; KEY_BYTES], [0u8; ABS_COUNT / 8]);
        let controller = ask(&file, 0x20 + evdev::EV_KEY as u32, &mut keys[..])
            && ask(&file, 0x20 + evdev::EV_ABS as u32, &mut abs[..])
            && bit(&keys, evdev::BTN_SOUTH)
            && bit(&abs, evdev::ABS_X)
            && bit(&abs, evdev::ABS_Y);
        if !controller {
            self.others.insert(number);
            return;
        }
        let mut ff_bits = [0u8; FF_BYTES];
        let has_rumble = writable && ask(&file, 0x20 + EV_FF as u32, &mut ff_bits[..]) && bit(&ff_bits, FF_RUMBLE);
        // SAFETY: plain integers; all zero is a value.
        let mut id: libc::input_id = unsafe { std::mem::zeroed() };
        ask(&file, 0x02, &mut id);
        let mut name = [0u8; 128];
        ask(&file, 0x06, &mut name[..]);
        let name = String::from_utf8_lossy(name.split(|b| *b == 0).next().unwrap_or_default()).into_owned();
        let axes: Vec<u16> = (0..ABS_COUNT as u16).filter(|c| bit(&abs, *c)).collect();
        let mut pad = Pad { number, file, writable, has_rumble, ff_id: None, last_rumble: (0, 0), layout: Layout::of(id.vendor, &axes), ranges: [(0, 0); ABS_COUNT], axes, reading: Reading::default() };
        pad.sync();
        out.push(Change::Found(number, if name.is_empty() { format!("event{number}") } else { name }));
        out.push(Change::State(number, pad.reading.state()));
        self.pads.push(pad);
    }

    fn remove(&mut self, number: u32, out: &mut Vec<Change>) {
        self.others.remove(&number);
        if let Some(at) = self.pads.iter().position(|p| p.number == number) {
            self.pads.remove(at);
            out.push(Change::Gone(number));
        }
    }

    /// What inotify says has come to `/dev/input` or gone from it.
    fn hotplug(&mut self, out: &mut Vec<Change>) {
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: the buffer is as long as it is said to be.
            let n = unsafe { libc::read(self.notify.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                return;
            }
            // Each is a struct inotify_event: wd, mask, cookie, len (four 32-bit numbers), then
            // `len` bytes of name.
            let (mut at, n) = (0, n as usize);
            while at + 16 <= n {
                let word = |i: usize| u32::from_ne_bytes(buf[at + i..at + i + 4].try_into().unwrap());
                let (mask, len) = (word(4), word(12) as usize);
                let name = buf.get(at + 16..at + 16 + len).unwrap_or_default();
                at += 16 + len;
                let name = name.split(|b| *b == 0).next().unwrap_or_default();
                let Some(number) = std::str::from_utf8(name).ok().and_then(number) else { continue };
                if mask & libc::IN_DELETE != 0 {
                    self.remove(number, out);
                } else {
                    self.add(number, out);
                }
            }
        }
    }
}

/// The number in `event<number>`.
fn number(name: &str) -> Option<u32> {
    name.strip_prefix("event")?.parse().ok()
}

impl Source for Evdev {
    fn wait(&mut self, _active: bool, until: Option<Duration>) -> Vec<Change> {
        let mut out = std::mem::take(&mut self.found);
        if !out.is_empty() {
            return out;
        }
        let fd = |fd: i32| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut fds = vec![fd(self.notify.as_raw_fd()), fd(self.wake.as_raw_fd())];
        fds.extend(self.pads.iter().map(|p| fd(p.file.as_raw_fd())));
        // Rounded up, so that a wait that is nearly over doesn't become a spin.
        let timeout = until.map_or(-1, |d| d.as_micros().div_ceil(1000).min(60_000) as i32);
        // SAFETY: the array is as long as it is said to be.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } <= 0 {
            return out;
        }
        if fds[1].revents != 0 {
            let mut count = 0u64;
            // SAFETY: an eventfd gives eight bytes.
            unsafe { libc::read(self.wake.as_raw_fd(), &mut count as *mut u64 as *mut libc::c_void, 8) };
        }
        let mut gone = Vec::new();
        for (pad, fd) in self.pads.iter_mut().zip(&fds[2..]) {
            if fd.revents == 0 {
                continue;
            }
            if pad.read() {
                out.push(Change::State(pad.number, pad.reading.state()));
            } else {
                gone.push(pad.number);
            }
        }
        for number in gone {
            self.remove(number, &mut out);
        }
        if fds[0].revents != 0 {
            self.hotplug(&mut out);
        }
        out
    }

    fn waker(&self) -> Option<Box<dyn Fn() + Send + Sync>> {
        let wake = self.wake.clone();
        Some(Box::new(move || {
            // SAFETY: an eventfd takes eight bytes; the descriptor lives as long as this does.
            unsafe { libc::write(wake.as_raw_fd(), &1u64 as *const u64 as *const libc::c_void, 8) };
        }))
    }

    fn rumble(&mut self, number: u32, large: u8, small: u8) {
        if let Some(pad) = self.pads.iter_mut().find(|p| p.number == number) {
            pad.rumble(large, small);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ff_effect_matches_linux_uapi_layout() {
        assert_eq!(size_of::<FfEffect>(), 48);
        assert_eq!(std::mem::offset_of!(FfEffect, id), 2);
        assert_eq!(std::mem::offset_of!(FfEffect, replay), 10);
        assert_eq!(std::mem::offset_of!(FfEffect, rumble), 16);
    }
}
