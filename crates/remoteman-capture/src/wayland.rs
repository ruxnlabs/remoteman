//! Capture of a Wayland output by the compositor's own protocol, `ext-image-copy-capture-v1`, for
//! desktops whose screen-cast portal asks on the screen before every capture (Hyprland's xdph:
//! its picker). wlroots-style compositors offer it: Hyprland 0.57, Sway 1.10, niri, river.
//!
//! The frames are DMA-BUFs we allocate ourselves with GBM, on the device the compositor names and
//! in a layout both it and the encoder's import take; the compositor copies each new picture of
//! the output into one. Two buffers take turns: while one is handed to `on_event`, the next
//! picture goes into the other. As with PipeWire, a buffer is only ours during the callback.
//!
//! It runs on a PipeWire main loop, so the caller stops it the same way as [`crate::run`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use pipewire as pw;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::WlPointer;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1};

use crate::{Cursor, CursorShape, Event, RawFrame};

/// DRM's XRGB8888 and ARGB8888: in memory B, G, R, then X or A, as the PipeWire path's BGRx and
/// BGRA.
const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
const LINEAR: u64 = 0;
/// A modifier the allocator picks itself (with GBM: no modifier asked for).
const INVALID: u64 = 0x00ff_ffff_ffff_ffff;

mod gbm {
    #![allow(non_camel_case_types)]
    use std::os::raw::{c_int, c_void};
    pub type gbm_device = c_void;
    pub type gbm_bo = c_void;
    pub const USE_RENDERING: u32 = 1 << 2;
    pub const USE_LINEAR: u32 = 1 << 4;
    #[link(name = "gbm")]
    unsafe extern "C" {
        pub fn gbm_create_device(fd: c_int) -> *mut gbm_device;
        pub fn gbm_device_destroy(device: *mut gbm_device);
        pub fn gbm_bo_create(device: *mut gbm_device, width: u32, height: u32, format: u32, flags: u32) -> *mut gbm_bo;
        pub fn gbm_bo_create_with_modifiers2(device: *mut gbm_device, width: u32, height: u32, format: u32, modifiers: *const u64, count: u32, flags: u32) -> *mut gbm_bo;
        pub fn gbm_bo_destroy(bo: *mut gbm_bo);
        pub fn gbm_bo_get_fd(bo: *mut gbm_bo) -> c_int;
        pub fn gbm_bo_get_modifier(bo: *mut gbm_bo) -> u64;
        pub fn gbm_bo_get_plane_count(bo: *mut gbm_bo) -> c_int;
        pub fn gbm_bo_get_stride_for_plane(bo: *mut gbm_bo, plane: c_int) -> u32;
        pub fn gbm_bo_get_offset(bo: *mut gbm_bo, plane: c_int) -> u32;
    }
}

/// A GBM device on a render node, for as long as its buffers live.
struct Gbm {
    device: *mut gbm::gbm_device,
    /// Which device it is (`st_rdev` of the node the compositor named).
    dev: u64,
    _fd: OwnedFd,
}

impl Gbm {
    fn open(dev: u64) -> Result<Self> {
        let path = render_node(dev).with_context(|| format!("no render node for the compositor's device {}:{}", libc::major(dev), libc::minor(dev)))?;
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).with_context(|| format!("open {}", path.display()))?;
        let fd = OwnedFd::from(file);
        // SAFETY: a valid open DRM node, kept open as long as the device (`_fd`).
        let device = unsafe { gbm::gbm_create_device(fd.as_raw_fd()) };
        if device.is_null() {
            bail!("GBM refused {}", path.display());
        }
        Ok(Self { device, dev, _fd: fd })
    }
}

impl Drop for Gbm {
    fn drop(&mut self) {
        // SAFETY: made by gbm_create_device; its buffers are gone before it (see `St::buffers`).
        unsafe { gbm::gbm_device_destroy(self.device) }
    }
}

/// The render node for a DRM device number, which may be the device's primary node.
fn render_node(dev: u64) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let nodes: Vec<_> = std::fs::read_dir("/dev/dri").ok()?.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD"))).collect();
    if let Some(p) = nodes.iter().find(|p| std::fs::metadata(p).is_ok_and(|m| m.rdev() == dev)) {
        return Some(p.clone());
    }
    // A primary node: its device's render node, by sysfs.
    let dir = format!("/sys/dev/char/{}:{}/device/drm", libc::major(dev), libc::minor(dev));
    let name = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).find(|n| n.starts_with("renderD"))?;
    Some(std::path::Path::new("/dev/dri").join(name))
}

/// One of our buffers, known to the compositor as `wl`.
struct Buf {
    bo: *mut gbm::gbm_bo,
    fd: OwnedFd,
    wl: WlBuffer,
    modifier: u64,
    offset: u32,
    stride: u32,
}

impl Drop for Buf {
    fn drop(&mut self) {
        self.wl.destroy();
        // SAFETY: made by gbm_bo_create*, and the compositor has been told it is gone.
        unsafe { gbm::gbm_bo_destroy(self.bo) }
    }
}

/// Which of the two capture sessions an object belongs to: the output's picture, or the
/// cursor's image.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Screen,
    Cursor,
}

/// A cursor image's buffer: shared memory, mapped here.
struct ShmBuf {
    wl: WlBuffer,
    pool: WlShmPool,
    map: *mut u8,
    len: usize,
    size: (u32, u32),
    _fd: OwnedFd,
}

impl Drop for ShmBuf {
    fn drop(&mut self) {
        self.wl.destroy();
        self.pool.destroy();
        // SAFETY: mapped by `ShmBuf::new` with this length, and no longer read.
        unsafe { libc::munmap(self.map.cast(), self.len) };
    }
}

impl ShmBuf {
    fn new(shm: &WlShm, (w, h): (u32, u32), qh: &QueueHandle<St>) -> Result<Self> {
        let len = (w as usize * h as usize * 4).max(4);
        // SAFETY: a new memfd, sized and mapped here; both checked.
        let fd = unsafe {
            let fd = libc::memfd_create(c"remoteman-cursor".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                bail!("memfd_create: {}", std::io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        // SAFETY: the memfd above.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            bail!("ftruncate: {}", std::io::Error::last_os_error());
        }
        // SAFETY: as above; the mapping lives as long as `ShmBuf`.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED {
            bail!("mmap: {}", std::io::Error::last_os_error());
        }
        let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
        let wl = pool.create_buffer(0, w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888, qh, ());
        Ok(Self { wl, pool, map: map.cast(), len, size: (w, h), _fd: fd })
    }

    /// The image as premultiplied RGBA (ARGB8888 is B, G, R, A in memory).
    fn rgba(&self) -> Vec<u8> {
        let n = self.size.0 as usize * self.size.1 as usize * 4;
        // SAFETY: the mapping is `len` ≥ `n` bytes, and the compositor is done writing (ready).
        let bytes = unsafe { std::slice::from_raw_parts(self.map, n) };
        let mut out = bytes.to_vec();
        for px in out.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        out
    }
}

/// Whether every pixel of an RGBA image is the same.
fn uniform(rgba: &[u8]) -> bool {
    let mut px = rgba.chunks_exact(4);
    let Some(first) = px.next() else { return true };
    px.all(|p| p == first)
}

/// Update stored cursor RGBA from a captured frame and report whether a cursor shape event should
/// be emitted.
///
/// Hyprland 0.57.2 (NVIDIA) hands back the cursor's image as one colour throughout, all black or
/// all clear, whatever the cursor looks like, and paints the cursor into the picture anyway. A
/// cursor is never one colour, so such an image is not passed on: instead emit an empty shape once
/// (and whenever clearing a prior real shape) so viewers hide their local pointer and show only
/// the cursor in the picture rather than two cursors.
fn apply_cursor_rgba(stored: &mut Option<(u32, u32, Vec<u8>)>, told_uniform: &mut bool, size: (u32, u32), rgba: Vec<u8>) -> bool {
    if uniform(&rgba) {
        let had_shape = stored.take().is_some();
        let first = !*told_uniform;
        if first {
            *told_uniform = true;
            eprintln!("the compositor's cursor image is one colour throughout: not passed on");
        }
        first || had_shape
    } else {
        *stored = Some((size.0, size.1, rgba));
        true
    }
}

/// The cursor, reported apart from the picture: where it is (its own session) and what it looks
/// like (a capture session of its image).
struct Cur {
    session: ExtImageCopyCaptureCursorSessionV1,
    capture: ExtImageCopyCaptureSessionV1,
    shm: WlShm,
    pending: Option<(u32, u32)>,
    buf: Option<ShmBuf>,
    on: bool,
    at: (i32, i32),
    hotspot: (i32, i32),
    /// The last image, to send again when only its hotspot changes.
    rgba: Option<(u32, u32, Vec<u8>)>,
    in_flight: bool,
    /// Said once that the compositor's images were unusable.
    told_uniform: bool,
}

impl Cur {
    fn capture(&mut self, qh: &QueueHandle<St>) {
        let Some(buf) = &self.buf else { return };
        if self.in_flight || buf.size.0 == 0 {
            return;
        }
        let frame = self.capture.create_frame(qh, (Kind::Cursor, 0, 0));
        frame.attach_buffer(&buf.wl);
        frame.damage_buffer(0, 0, buf.size.0 as i32, buf.size.1 as i32);
        frame.capture();
        self.in_flight = true;
    }

    fn report(&self, shape: bool) -> Event<'static> {
        let shape = shape.then(|| match &self.rgba {
            Some((width, height, rgba)) => CursorShape { width: *width, height: *height, hot_x: self.hotspot.0, hot_y: self.hotspot.1, rgba: rgba.clone() },
            None => CursorShape { width: 0, height: 0, hot_x: 0, hot_y: 0, rgba: Vec::new() },
        });
        Event::Cursor(Cursor { on_screen: self.on, x: self.at.0, y: self.at.1, shape })
    }
}

/// Beat-based capture pacer for `ext-image-copy-capture-v1`.
///
/// Caps capture requests to `fps` while arming slightly before each ideal beat (`lead`) so a
/// compositor running at the exact target rate (e.g. 60 Hz -> 60 Hz) never misses its own
/// refresh due to sub-millisecond jitter, yet a 240 Hz output streaming to a 60 Hz viewer skips
/// intermediate refreshes before the compositor even copies them.
#[derive(Debug)]
struct BeatPacer {
    period: Duration,
    lead: Duration,
    next_due: Option<Instant>,
}

impl BeatPacer {
    fn new(fps: u32) -> Option<Self> {
        if fps == 0 {
            return None;
        }
        let period = Duration::from_nanos(1_000_000_000 / fps.clamp(1, 1000) as u64);
        let lead = (period / 4).min(Duration::from_millis(2));
        Some(Self { period, lead, next_due: None })
    }

    /// Record that a frame completed at `now` and return the earliest instant at which the next
    /// `capture()` request should be submitted (`None` = submit immediately).
    fn next_capture_at(&mut self, now: Instant) -> Option<Instant> {
        let next = match self.next_due {
            None => now + self.period,
            Some(prev) if now >= prev + self.period => now + self.period,
            Some(prev) if now + self.lead < prev => prev,
            Some(prev) => prev + self.period,
        };
        self.next_due = Some(next);
        let trigger = next.checked_sub(self.lead).unwrap_or(next);
        (trigger > now).then_some(trigger)
    }

    fn reset(&mut self) {
        self.next_due = None;
    }
}

/// Non-blocking `CLOCK_MONOTONIC` timerfd integrated into the PipeWire event loop so paced
/// captures wake at the exact beat with zero polling and zero extra threads.
struct TimerFd(OwnedFd);

impl TimerFd {
    fn new() -> Result<Self> {
        // SAFETY: plain Linux syscall creating a non-blocking CLOEXEC monotonic timerfd.
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_MONOTONIC, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC) };
        if fd < 0 {
            bail!("timerfd_create: {}", std::io::Error::last_os_error());
        }
        // SAFETY: newly created fd owned exclusively here.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    fn arm(&self, delay: Duration) {
        let mut secs = delay.as_secs() as libc::time_t;
        let mut nsec = delay.subsec_nanos() as libc::c_long;
        if secs == 0 && nsec == 0 {
            nsec = 1;
        }
        if secs < 0 {
            secs = 0;
            nsec = 1;
        }
        let its = libc::itimerspec {
            it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
            it_value: libc::timespec { tv_sec: secs, tv_nsec: nsec },
        };
        // SAFETY: valid timerfd and initialized `itimerspec`.
        unsafe { libc::timerfd_settime(self.0.as_raw_fd(), 0, &its, std::ptr::null_mut()) };
    }

    fn disarm(&self) {
        let its = libc::itimerspec {
            it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
            it_value: libc::timespec { tv_sec: 0, tv_nsec: 0 },
        };
        // SAFETY: valid timerfd and zeroed `itimerspec` to disarm.
        unsafe { libc::timerfd_settime(self.0.as_raw_fd(), 0, &its, std::ptr::null_mut()) };
    }

    fn drain(&self) {
        let mut exp = 0u64;
        // SAFETY: reading 8-byte expiration counter into initialized stack slot.
        unsafe {
            libc::read(self.0.as_raw_fd(), (&raw mut exp).cast(), size_of::<u64>());
        }
    }
}

/// What the compositor says a buffer must be, gathered until its `done`.
#[derive(Default, Clone)]
struct Constraints {
    size: Option<(u32, u32)>,
    device: Option<u64>,
    /// DRM format and the modifiers it can be in.
    formats: HashMap<u32, Vec<u64>>,
}

struct St {
    on_event: Box<dyn FnMut(Event)>,
    /// The layouts the encoder's import takes.
    want: Vec<u64>,
    session: ExtImageCopyCaptureSessionV1,
    dmabuf: ZwpLinuxDmabufV1,
    gathering: Constraints,
    /// The buffers' size and format, once allocated.
    size: (u32, u32),
    format: u32,
    buffers: Vec<Buf>,
    gbm: Option<Gbm>,
    /// Bumped with each new set of buffers, so a frame of an older set is let go.
    generation: u32,
    next: usize,
    in_flight: bool,
    /// Optional target-FPS beat pacer and deferred capture schedule.
    pacer: Option<BeatPacer>,
    timer: Option<Rc<TimerFd>>,
    capture_due: Option<Instant>,
    /// Why capture ended, when it did.
    ended: Option<String>,
    cursor: Option<Cur>,
}

/// Resolve the DRM format modifier reported for an allocated buffer.
/// Legacy `gbm_bo_create(..., USE_LINEAR)` can return `INVALID` on Mesa radeonsi even though the
/// buffer is row-major linear; when only `LINEAR` was negotiated, report `LINEAR` explicitly so
/// cross-GPU Vulkan imports honor the buffer's row pitch.
fn resolved_modifier(linear_only: bool, raw_modifier: u64) -> u64 {
    if linear_only && raw_modifier == INVALID { LINEAR } else { raw_modifier }
}

impl St {
    fn cancel_deferred(&mut self) {
        self.capture_due = None;
        if let Some(t) = &self.timer {
            t.disarm();
        }
    }

    fn arm_capture_at(&mut self, at: Instant) {
        let now = Instant::now();
        if let Some(t) = &self.timer {
            self.capture_due = Some(at);
            t.arm(at.saturating_duration_since(now));
        }
    }

    /// New buffers for what the compositor said, then the next capture.
    fn reallocate(&mut self, c: Constraints, qh: &QueueHandle<St>) {
        self.cancel_deferred();
        if let Some(p) = &mut self.pacer {
            p.reset();
        }
        self.buffers.clear();
        self.generation = self.generation.wrapping_add(1);
        match self.allocate(&c, qh) {
            Ok(()) => {
                let (width, height) = self.size;
                let modifier = self.buffers[0].modifier;
                (self.on_event)(Event::Format { width, height, modifier });
                if !self.in_flight {
                    self.capture(qh);
                }
            }
            Err(e) => self.ended = Some(format!("{e:#}")),
        }
    }

    fn allocate(&mut self, c: &Constraints, qh: &QueueHandle<St>) -> Result<()> {
        let (width, height) = c.size.context("the compositor gave no buffer size")?;
        let dev = c.device.context("the compositor offers no DMA-BUFs for this capture")?;
        if self.gbm.as_ref().is_none_or(|g| g.dev != dev) {
            self.gbm = Some(Gbm::open(dev)?);
        }
        let gbm = self.gbm.as_ref().unwrap();
        let (format, theirs) = [XRGB8888, ARGB8888].into_iter().find_map(|f| c.formats.get(&f).map(|m| (f, m))).context("the compositor offers neither XRGB8888 nor ARGB8888 DMA-BUFs")?;
        let both: Vec<u64> = self.want.iter().copied().filter(|m| theirs.contains(m)).collect();
        if both.is_empty() {
            bail!("no buffer layout both the compositor ({theirs:x?}) and the encoder ({:x?}) take", self.want);
        }
        let linear_only = both == [LINEAR];
        let mut buffers = Vec::new();
        for _ in 0..2 {
            // SAFETY: a live device; the modifier list outlives the call.
            let bo = unsafe {
                if linear_only {
                    let mods = [LINEAR];
                    let bo = gbm::gbm_bo_create_with_modifiers2(gbm.device, width, height, format, mods.as_ptr(), mods.len() as u32, gbm::USE_RENDERING);
                    if !bo.is_null() { bo } else { gbm::gbm_bo_create(gbm.device, width, height, format, gbm::USE_RENDERING | gbm::USE_LINEAR) }
                } else {
                    let mods: Vec<u64> = both.iter().copied().filter(|&m| m != INVALID).collect();
                    gbm::gbm_bo_create_with_modifiers2(gbm.device, width, height, format, mods.as_ptr(), mods.len() as u32, gbm::USE_RENDERING)
                }
            };
            if bo.is_null() {
                bail!("GBM couldn't make a {width}x{height} buffer in any of {both:x?}");
            }
            // SAFETY: `bo` is live; each value read is about it.
            let (planes, raw_modifier, raw_fd, stride, offset) = unsafe { (gbm::gbm_bo_get_plane_count(bo), gbm::gbm_bo_get_modifier(bo), gbm::gbm_bo_get_fd(bo), gbm::gbm_bo_get_stride_for_plane(bo, 0), gbm::gbm_bo_get_offset(bo, 0)) };
            let modifier = resolved_modifier(linear_only, raw_modifier);
            if planes != 1 || raw_fd < 0 {
                // SAFETY: as above; nothing else holds it.
                unsafe {
                    if raw_fd >= 0 {
                        libc::close(raw_fd);
                    }
                    gbm::gbm_bo_destroy(bo)
                };
                bail!("GBM's buffer has {planes} planes; one is taken");
            }
            // SAFETY: a new fd that GBM handed over to us.
            let fd = unsafe { OwnedFd::from_raw_fd(raw_fd as RawFd) };
            let params = self.dmabuf.create_params(qh, ());
            params.add(fd.as_fd(), 0, offset, stride, (modifier >> 32) as u32, modifier as u32);
            let wl = params.create_immed(width as i32, height as i32, format, zwp_linux_buffer_params_v1::Flags::empty(), qh, ());
            params.destroy();
            buffers.push(Buf { bo, fd, wl, modifier, offset, stride });
        }
        self.size = (width, height);
        self.format = format;
        self.buffers = buffers;
        self.next = 0;
        Ok(())
    }

    /// Ask for the next picture in the next buffer.
    fn capture(&mut self, qh: &QueueHandle<St>) {
        let Some(buf) = self.buffers.get(self.next) else { return };
        let frame = self.session.create_frame(qh, (Kind::Screen, self.generation, self.next));
        frame.attach_buffer(&buf.wl);
        frame.damage_buffer(0, 0, self.size.0 as i32, self.size.1 as i32);
        frame.capture();
        self.in_flight = true;
    }
}

/// Run capture of the output named `output` (its `wl_output` name, such as `HEADLESS-2`) on this
/// thread until `quit` fires or the compositor ends it. `modifiers`: the layouts the caller can
/// import. With `cursor` the compositor leaves the cursor out of the picture and it comes as
/// [`Event::Cursor`]; otherwise it is drawn in.
pub fn run(output: &str, cursor: bool, modifiers: &[u64], on_event: Box<dyn FnMut(Event)>, quit: pw::channel::Receiver<()>) -> Result<()> {
    run_paced(output, 0, cursor, modifiers, on_event, quit)
}

/// Like [`run`], capping capture requests to `fps` (0 = uncapped) via a `CLOCK_MONOTONIC` beat
/// pacer so a high-refresh output (e.g. 240 Hz) streaming to a 60 Hz viewer never triggers 240
/// compositor copies and GPU conversions per second.
pub fn run_paced(output: &str, fps: u32, cursor: bool, modifiers: &[u64], on_event: Box<dyn FnMut(Event)>, quit: pw::channel::Receiver<()>) -> Result<()> {
    let conn = Connection::connect_to_env().context("connect to the Wayland compositor")?;
    let (globals, queue) = registry_queue_init::<St>(&conn).context("the compositor's globals")?;
    let qh = queue.handle();
    let sources: ExtOutputImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1, ()).context("the compositor offers no ext-image-capture-source (output capture)")?;
    let copy: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1, ()).context("the compositor offers no ext-image-copy-capture")?;
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ()).context("the compositor offers no linux-dmabuf")?;
    // Every output, to find ours by name (wl_output 4 says it), on a queue of its own.
    struct Names(HashMap<u32, String>);
    impl Dispatch<WlOutput, u32> for Names {
        fn event(st: &mut Self, _: &WlOutput, event: wl_output::Event, global: &u32, _: &Connection, _: &QueueHandle<Self>) {
            if let wl_output::Event::Name { name } = event {
                st.0.insert(*global, name);
            }
        }
    }
    impl Dispatch<WlRegistry, GlobalListContents> for Names {
        fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    let mut names_queue: EventQueue<Names> = conn.new_event_queue();
    let nqh = names_queue.handle();
    let named: Vec<(u32, WlOutput)> = globals.contents().with_list(|list| list.iter().filter(|g| g.interface == "wl_output" && g.version >= 4).map(|g| (g.name, globals.registry().bind::<WlOutput, _, _>(g.name, 4, &nqh, g.name))).collect());
    let mut names = Names(HashMap::new());
    names_queue.roundtrip(&mut names).context("the outputs' names")?;
    let global = names.0.iter().find(|(_, n)| n.as_str() == output).map(|(g, _)| *g).with_context(|| format!("no output called {output} (there are {:?})", names.0.values().collect::<Vec<_>>()))?;
    let mut ours = None;
    for (g, o) in named {
        if g == global { ours = Some(o) } else { o.release() }
    }
    let ours = ours.context("the output went")?;
    let source: ExtImageCaptureSourceV1 = sources.create_source(&ours, &qh, ());
    let options = if cursor { Options::empty() } else { Options::PaintCursors };
    let session = copy.create_session(&source, options, &qh, Kind::Screen);
    let cursor_apart = if cursor {
        let seat: WlSeat = globals.bind(&qh, 1..=9, ()).context("the compositor offers no seat")?;
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).context("the compositor offers no shared memory")?;
        let pointer = seat.get_pointer(&qh, ());
        let session = copy.create_pointer_cursor_session(&source, &pointer, &qh, ());
        let capture = session.get_capture_session(&qh, Kind::Cursor);
        Some(Cur { session, capture, shm, pending: None, buf: None, on: false, at: (0, 0), hotspot: (0, 0), rgba: None, in_flight: false, told_uniform: false })
    } else {
        None
    };

    let pacer = BeatPacer::new(fps);
    let timer = if pacer.is_some() { Some(Rc::new(TimerFd::new()?)) } else { None };
    let st = St {
        on_event,
        want: modifiers.to_vec(),
        session,
        dmabuf,
        gathering: Constraints::default(),
        size: (0, 0),
        format: 0,
        buffers: Vec::new(),
        gbm: None,
        generation: 0,
        next: 0,
        in_flight: false,
        pacer,
        timer: timer.clone(),
        capture_due: None,
        ended: None,
        cursor: cursor_apart,
    };
    let state = Rc::new(RefCell::new((queue, st)));
    conn.flush().context("talk to the compositor")?;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    struct Fd(RawFd);
    impl AsRawFd for Fd {
        fn as_raw_fd(&self) -> RawFd {
            self.0
        }
    }
    let (s, ml, c) = (state.clone(), mainloop.clone(), conn.clone());
    let step = move || -> Result<()> {
        let mut guard = s.borrow_mut();
        let (queue, st) = &mut *guard;
        queue.dispatch_pending(st)?;
        c.flush()?;
        if let Some(read) = queue.prepare_read() {
            // Readable, or this would wait: the loop only calls when it is.
            let _ = read.read();
        }
        queue.dispatch_pending(st)?;
        c.flush()?;
        Ok(())
    };
    let (s2, ml2) = (state.clone(), ml.clone());
    let _io = mainloop.loop_().add_io(Fd(conn.backend().poll_fd().as_raw_fd()), pw::spa::support::system::IoFlags::IN, move |_| {
        if let Err(e) = step() {
            s2.borrow_mut().1.ended = Some(format!("the compositor: {e}"));
        }
        if s2.borrow().1.ended.is_some() {
            ml2.quit();
        }
    });
    let _timer_io = timer.as_ref().map(|t| {
        let t = t.clone();
        let (s3, ml3, c3) = (state.clone(), mainloop.clone(), conn.clone());
        mainloop.loop_().add_io(Fd(t.as_raw_fd()), pw::spa::support::system::IoFlags::IN, move |_| {
            t.drain();
            let mut guard = s3.borrow_mut();
            let (queue, st) = &mut *guard;
            if st.ended.is_none() && !st.in_flight
                && let Some(due) = st.capture_due
            {
                let now = Instant::now();
                if now >= due {
                    st.capture_due = None;
                    let qh = queue.handle();
                    st.capture(&qh);
                    if let Err(e) = c3.flush() {
                        st.ended = Some(format!("the compositor: {e}"));
                    }
                } else {
                    t.arm(due.saturating_duration_since(now));
                }
            }
            if st.ended.is_some() {
                ml3.quit();
            }
        })
    });
    // Anything already read (the session's first constraints) without waiting for the fd.
    {
        let mut guard = state.borrow_mut();
        let (queue, st) = &mut *guard;
        queue.roundtrip(st).context("the capture session")?;
    }
    // What that asked for (the first capture) goes out now: the loop only flushes when the
    // compositor next says something.
    conn.flush().context("talk to the compositor")?;
    let ml3 = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |()| ml3.quit());
    if state.borrow().1.ended.is_none() {
        mainloop.run();
    }
    let mut guard = state.borrow_mut();
    let st = &mut guard.1;
    st.cancel_deferred();
    st.buffers.clear();
    if let Some(c) = st.cursor.take() {
        c.capture.destroy();
        c.session.destroy();
    }
    st.session.destroy();
    source.destroy();
    let _ = conn.flush();
    match st.ended.take() {
        Some(why) if why != "quit" => bail!("{why}"),
        _ => Ok(()),
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, Kind> for St {
    fn event(st: &mut Self, _: &ExtImageCopyCaptureSessionV1, event: ext_image_copy_capture_session_v1::Event, kind: &Kind, _: &Connection, qh: &QueueHandle<Self>) {
        use ext_image_copy_capture_session_v1::Event as E;
        if *kind == Kind::Cursor {
            let Some(c) = st.cursor.as_mut() else { return };
            match event {
                E::BufferSize { width, height } => c.pending = Some((width, height)),
                E::Done => {
                    let size = c.pending.take().unwrap_or((0, 0));
                    if c.buf.as_ref().is_none_or(|b| b.size != size) {
                        c.buf = None;
                        if size.0 > 0 && size.1 > 0 {
                            match ShmBuf::new(&c.shm, size, qh) {
                                Ok(b) => c.buf = Some(b),
                                Err(e) => eprintln!("cursor image: {e:#}"),
                            }
                        } else {
                            c.rgba = None;
                            let report = c.report(true);
                            (st.on_event)(report);
                            return;
                        }
                    }
                    c.capture(qh);
                }
                // Without its image the cursor still has a place.
                E::Stopped => c.buf = None,
                _ => {}
            }
            return;
        }
        match event {
            E::BufferSize { width, height } => st.gathering.size = Some((width, height)),
            E::DmabufDevice { device } => {
                if let Ok(bytes) = <[u8; 8]>::try_from(device.as_slice()) {
                    st.gathering.device = Some(u64::from_ne_bytes(bytes));
                }
            }
            E::DmabufFormat { format, modifiers } => {
                let mods = modifiers.chunks_exact(8).map(|c| u64::from_ne_bytes(c.try_into().unwrap())).collect();
                st.gathering.formats.insert(format, mods);
            }
            E::Done => {
                let c = std::mem::take(&mut st.gathering);
                st.reallocate(c, qh);
            }
            E::Stopped => st.ended = Some("the compositor stopped the capture (the output went?)".into()),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, (Kind, u32, usize)> for St {
    fn event(st: &mut Self, frame: &ExtImageCopyCaptureFrameV1, event: ext_image_copy_capture_frame_v1::Event, &(kind, generation, index): &(Kind, u32, usize), _: &Connection, qh: &QueueHandle<Self>) {
        use ext_image_copy_capture_frame_v1::Event as E;
        if kind == Kind::Cursor {
            let Some(c) = st.cursor.as_mut() else { return };
            match event {
                E::Ready => {
                    frame.destroy();
                    c.in_flight = false;
                    if let Some(b) = &c.buf {
                        let rgba = b.rgba();
                        if apply_cursor_rgba(&mut c.rgba, &mut c.told_uniform, b.size, rgba) {
                            let report = c.report(true);
                            (st.on_event)(report);
                        }
                    }
                    // The next image comes when the cursor changes.
                    c.capture(qh);
                }
                E::Failed { .. } => {
                    frame.destroy();
                    c.in_flight = false;
                }
                _ => {}
            }
            return;
        }
        match event {
            E::Ready => {
                frame.destroy();
                st.in_flight = false;
                if generation != st.generation {
                    st.cancel_deferred();
                    st.capture(qh);
                    return;
                }
                // Schedule the next picture into the other buffer: immediately when uncapped or
                // already on beat, or deferred via `timerfd` when pacing a higher-refresh output.
                let due = st.pacer.as_mut().and_then(|p| p.next_capture_at(Instant::now()));
                st.next = (index + 1) % st.buffers.len().max(1);
                match due {
                    None => st.capture(qh),
                    Some(at) => st.arm_capture_at(at),
                }
                if let Some(b) = st.buffers.get(index) {
                    let frame = RawFrame { fd: b.fd.as_raw_fd(), modifier: b.modifier, offset: b.offset, stride: b.stride, width: st.size.0, height: st.size.1 };
                    (st.on_event)(Event::Frame(&frame));
                }
                // If conversion ran past the scheduled beat, submit immediately instead of waiting
                // for a timerfd roundtrip.
                if let Some(at) = st.capture_due
                    && Instant::now() >= at
                    && !st.in_flight
                    && st.ended.is_none()
                {
                    st.cancel_deferred();
                    st.capture(qh);
                }
            }
            E::Failed { reason } => {
                frame.destroy();
                st.in_flight = false;
                st.cancel_deferred();
                match reason {
                    // New constraints follow with a `done`, which reallocates and captures.
                    WEnum::Value(FailureReason::BufferConstraints) => {}
                    WEnum::Value(FailureReason::Stopped) => st.ended = Some("the compositor stopped the capture".into()),
                    _ => st.capture(qh),
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for St {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for St {
    fn event(st: &mut Self, _: &ExtImageCopyCaptureCursorSessionV1, event: ext_image_copy_capture_cursor_session_v1::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        use ext_image_copy_capture_cursor_session_v1::Event as E;
        let Some(c) = st.cursor.as_mut() else { return };
        let shape = match event {
            E::Enter => {
                c.on = true;
                // A failed image capture is tried again when the cursor comes back.
                c.capture(qh);
                false
            }
            E::Leave => {
                c.on = false;
                false
            }
            E::Position { x, y } => {
                c.at = (x, y);
                false
            }
            E::Hotspot { x, y } => {
                c.hotspot = (x, y);
                c.rgba.is_some()
            }
            _ => return,
        };
        let report = c.report(shape);
        (st.on_event)(report);
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for St {
    fn event(_: &mut Self, _: &ZwpLinuxDmabufV1, _: zwp_linux_dmabuf_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for St {
    fn event(_: &mut Self, _: &ZwpLinuxBufferParamsV1, _: zwp_linux_buffer_params_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlBuffer, ()> for St {
    fn event(_: &mut Self, _: &WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(St: ignore ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(St: ignore WlSeat);
delegate_noop!(St: ignore WlPointer);
delegate_noop!(St: ignore WlShm);
delegate_noop!(St: ignore WlShmPool);
delegate_noop!(St: ignore ExtImageCaptureSourceV1);
delegate_noop!(St: ignore ExtImageCopyCaptureManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_cursor_emits_empty_shape_once_and_on_clear() {
        let mut stored = None;
        let mut told = false;
        let black = vec![0, 0, 0, 255, 0, 0, 0, 255];
        // First uniform frame emits an empty shape so viewers hide their local pointer.
        assert!(apply_cursor_rgba(&mut stored, &mut told, (2, 1), black.clone()));
        assert!(stored.is_none());
        assert!(told);
        // Repeated uniform frames do not spam empty shapes.
        assert!(!apply_cursor_rgba(&mut stored, &mut told, (2, 1), black.clone()));
        assert!(stored.is_none());
        // A real cursor image is stored and emitted.
        let real = vec![0, 0, 0, 255, 255, 255, 255, 255];
        assert!(apply_cursor_rgba(&mut stored, &mut told, (2, 1), real.clone()));
        assert_eq!(stored, Some((2, 1, real)));
        // Returning to a uniform frame clears the stored shape and emits an empty shape once.
        assert!(apply_cursor_rgba(&mut stored, &mut told, (2, 1), black.clone()));
        assert!(stored.is_none());
        assert!(!apply_cursor_rgba(&mut stored, &mut told, (2, 1), black));
    }

    #[test]
    fn beat_pacer_caps_240hz_to_60hz_and_keeps_60hz_full_rate() {
        assert!(BeatPacer::new(0).is_none());

        // Simulate a 240 Hz output (4.166 ms commits) targeting a 60 Hz viewer.
        let mut pacer = BeatPacer::new(60).unwrap();
        let t0 = Instant::now();
        let refresh = Duration::from_nanos(1_000_000_000 / 240);
        let mut captures = 0u32;
        let mut armed_at: Option<Instant> = Some(t0);
        for i in 0..240u32 {
            let commit = t0 + refresh * i;
            if armed_at.is_some_and(|t| commit >= t) {
                captures += 1;
                armed_at = Some(pacer.next_capture_at(commit).unwrap_or(commit));
            }
        }
        assert!((59..=61).contains(&captures), "expected ~60 captures on 240 Hz output, got {captures}");

        // Simulate a 60 Hz output with ±1 ms jitter targeting a 60 Hz viewer: zero missed frames.
        let mut p60 = BeatPacer::new(60).unwrap();
        let mut armed_at = Some(t0);
        let mut got = 0u32;
        let period60 = Duration::from_nanos(1_000_000_000 / 60);
        for i in 0..60u32 {
            let jitter_us = if i % 2 == 0 { 800 } else { 0 };
            let commit = t0 + period60 * i + Duration::from_micros(jitter_us);
            assert!(armed_at.is_some_and(|t| commit >= t), "missed 60 Hz commit {i}");
            got += 1;
            armed_at = Some(p60.next_capture_at(commit).unwrap_or(commit));
        }
        assert_eq!(got, 60);

        // Idle gap > 1 period re-anchors cleanly instead of bursting.
        let after_idle = t0 + Duration::from_secs(5);
        let next = p60.next_capture_at(after_idle).expect("must pace after idle wake");
        assert!(next > after_idle && next <= after_idle + period60);
    }

    #[test]
    fn resolved_modifier_maps_invalid_to_linear_only_when_linear_negotiated() {
        assert_eq!(resolved_modifier(true, INVALID), LINEAR);
        assert_eq!(resolved_modifier(true, LINEAR), LINEAR);
        assert_eq!(resolved_modifier(false, INVALID), INVALID);
        assert_eq!(resolved_modifier(false, 0x1234), 0x1234);
    }
}
