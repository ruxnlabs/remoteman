//! The cursor, for clients that draw it themselves: its image when it changes and its place
//! many times a second, asked of Windows (`GetCursorInfo`), so it works with any display.
//!
//! What keeps the cursor out of the picture is the display driver, not this file: with its
//! hardware cursor on (the Guesthouse driver's default) Windows hands the driver ordinary
//! cursors apart from the frames, so the frames this host captures have no cursor in them.
//! Inverting pixels, common in text cursors, get a contrasting outline in `stand_in`.
//!
//! The other side of it: a client that does not ask for the cursor, and every second display
//! (the protocol has no cursor channel for one), gets it drawn into the picture: the same
//! image and place go into a [`Drawn`] that the picture's pipeline reads, and each change wakes
//! the pipeline, which takes the driver's last frame again and encodes it with the pointer on
//! it (the driver sends no new frame when only the pointer moves).
//!
//! Like input, this only works in the desktop's own session (see `input.rs`).

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use remoteman_core::CursorShape;
use remoteman_core::host::Link;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC};
use windows::Win32::System::Memory::{FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile};
use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, HICON, ICONINFO};
use windows::core::HSTRING;

use crate::display::Area;

mod shape_cache;

const VDD_CURSOR_MAGIC: u32 = 0x5A56_4355;
const VDD_CURSOR_VERSION: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct VddCursorMeta {
    magic: u32,
    version: u32,
    is_visible: u32,
    position_x: i32,
    position_y: i32,
    position_id: u32,
    shape_id: u32,
    shape_type: u32,
    width: u32,
    height: u32,
    pitch: u32,
    x_hot: i32,
    y_hot: i32,
    sdr_white_level_x1000: u32,
    shape_buffer_size: u32,
    publication_sequence: u32,
    last_update_qpc: u64,
}

const _: () = assert!(size_of::<VddCursorMeta>() == 72);
const _: () = assert!(std::mem::offset_of!(VddCursorMeta, magic) == 0);
const _: () = assert!(std::mem::offset_of!(VddCursorMeta, version) == 4);
const _: () = assert!(std::mem::offset_of!(VddCursorMeta, is_visible) == 8);
const _: () = assert!(std::mem::offset_of!(VddCursorMeta, publication_sequence) == 60);

/// Combine Win32 `GetCursorInfo` visibility with the display driver's hardware-cursor state.
/// When the driver exports `IsVisible == 0`, DWM is compositing a software cursor into the
/// frame (or the cursor is hidden), so sending it out-of-band would draw two cursors.
fn combine_visibility(os_visible: bool, vdd_hw_visible: Option<bool>) -> bool {
    os_visible && vdd_hw_visible.unwrap_or(true)
}

struct VddCursor {
    monitor: u32,
    mapping: Option<HANDLE>,
    view: *const VddCursorMeta,
    next_try: Instant,
}

// SAFETY: only accessed from the single cursor polling thread.
unsafe impl Send for VddCursor {}

impl VddCursor {
    fn new(monitor: u32) -> Self {
        Self { monitor, mapping: None, view: std::ptr::null(), next_try: Instant::now() }
    }

    fn ensure_open(&mut self) -> bool {
        if !self.view.is_null() {
            return true;
        }
        let now = Instant::now();
        if now < self.next_try {
            return false;
        }
        self.next_try = now + Duration::from_millis(500);
        let name = HSTRING::from(format!("Global\\RemotemanDisplay_CursorMeta_{}", self.monitor));
        // SAFETY: read-only mapping opened by name; handles are closed on Drop.
        let Ok(mapping) = (unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, &name) }) else {
            return false;
        };
        let mapped = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, size_of::<VddCursorMeta>()) };
        if mapped.Value.is_null() {
            unsafe {
                let _ = CloseHandle(mapping);
            }
            return false;
        }
        self.mapping = Some(mapping);
        self.view = mapped.Value.cast::<VddCursorMeta>();
        true
    }

    fn hw_visible(&mut self) -> Option<bool> {
        if !self.ensure_open() {
            return None;
        }
        // SAFETY: `self.view` maps at least `size_of::<VddCursorMeta>()` bytes for read.
        unsafe {
            let meta = self.view;
            let seq_ptr = &raw const (*meta).publication_sequence;
            for _ in 0..4 {
                let s1 = std::ptr::read_volatile(seq_ptr);
                std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
                if s1 & 1 != 0 {
                    std::hint::spin_loop();
                    continue;
                }
                let magic = std::ptr::read_volatile(&raw const (*meta).magic);
                let version = std::ptr::read_volatile(&raw const (*meta).version);
                let is_visible = std::ptr::read_volatile(&raw const (*meta).is_visible);
                std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
                let s2 = std::ptr::read_volatile(seq_ptr);
                if s1 != s2 || s2 & 1 != 0 {
                    continue;
                }
                if magic == VDD_CURSOR_MAGIC && version == VDD_CURSOR_VERSION {
                    return Some(is_visible != 0);
                }
                return None;
            }
        }
        None
    }
}

impl Drop for VddCursor {
    fn drop(&mut self) {
        if !self.view.is_null() {
            // SAFETY: view returned by MapViewOfFile.
            let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view.cast_mut().cast() }) };
            self.view = std::ptr::null();
        }
        if let Some(mapping) = self.mapping.take() {
            // SAFETY: handle returned by OpenFileMappingW.
            let _ = unsafe { CloseHandle(mapping) };
        }
    }
}

/// The hot spot in display fractions. A point on the right or bottom edge is
/// already outside this display, even if Windows shows the cursor there.
fn position_on(info: &CURSORINFO, a: Area) -> (f32, f32, bool) {
    let (x, y) = (info.ptScreenPos.x - a.left, info.ptScreenPos.y - a.top);
    let on = x >= 0 && y >= 0 && (x as u32) < a.width && (y as u32) < a.height;
    let visible = info.flags.0 & CURSOR_SHOWING.0 != 0 && on;
    (x as f32 / a.width.max(1) as f32, y as f32 / a.height.max(1) as f32, visible)
}

/// Read on the input thread, independent of the cursor thread's polling interval.
pub struct ClickProbe {
    area: Arc<Mutex<Area>>,
    timing: Option<(u64, Duration)>,
}

impl ClickProbe {
    pub fn new(area: Arc<Mutex<Area>>) -> Self {
        let timing = (std::env::var("RM_CLICK_TIMING").as_deref() == Ok("1")).then_some((0, Duration::ZERO));
        Self { area, timing }
    }

    pub fn before(&self) -> Option<[f32; 2]> {
        // Keep RM_CLICK_TIMING specific to the original post-injection query.
        Self::query(&self.area, None)
    }

    pub fn after(&mut self) -> Option<[f32; 2]> {
        Self::query(&self.area, self.timing.as_mut())
    }

    fn query(area: &Mutex<Area>, timing: Option<&mut (u64, Duration)>) -> Option<[f32; 2]> {
        // Both queries run on the input thread after following the desktop.
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        let start = timing.as_ref().map(|_| Instant::now());
        // SAFETY: `info` is sized as the call wants.
        let result = unsafe { GetCursorInfo(&mut info) };
        if let (Some(start), Some((count, total))) = (start, timing) {
            *total += start.elapsed();
            *count += 1;
        }
        result.ok()?;
        // Never hold up subsequent input while the display area is being updated.
        let (x, y, visible) = position_on(&info, *area.try_lock().ok()?);
        visible.then_some([x, y])
    }
}

impl Drop for ClickProbe {
    fn drop(&mut self) {
        if let Some((queries, total)) = self.timing && queries > 0 {
            tracing::info!(queries, mean_us = total.as_secs_f64() * 1e6 / queries as f64, "GetCursorInfo after button down");
        }
    }
}

/// The pointer as a picture draws it: its image (RGBA, colour premultiplied), where its top
/// left corner is in the picture's pixels, and whether it is shown. `serial` counts changes;
/// `shape_serial` changes of the image alone.
#[derive(Default)]
pub struct Pointer {
    pub shape: Option<CursorShape>,
    pub shape_serial: u64,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub serial: u64,
}

/// A pointer drawn into a picture, shared between the cursor's thread and the picture's.
#[derive(Default)]
pub struct Drawn {
    pub now: Mutex<Pointer>,
    /// Wakes the picture's thread (set by the pipeline when it starts).
    wake: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Drawn {
    pub fn set_wake(&self, wake: Box<dyn Fn() + Send>) {
        *self.wake.lock().unwrap() = Some(wake);
    }

    fn changed(&self, change: impl FnOnce(&mut Pointer) -> bool) {
        let woke = {
            let mut p = self.now.lock().unwrap();
            let did = change(&mut p);
            if did {
                p.serial += 1;
            }
            did
        };
        if woke {
            if let Some(wake) = self.wake.lock().unwrap().as_ref() {
                wake();
            }
        }
    }
}

pub struct Cursor {
    wake: Arc<(Mutex<(bool, bool)>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Cursor {
    /// Wake the cursor thread immediately after injecting pointer movement so the client learns
    /// the new position without waiting for the idle 4 ms poll interval.
    pub fn wake(&self) {
        let (lock, cvar) = &*self.wake;
        if let Ok(mut state) = lock.lock() {
            state.1 = true;
            cvar.notify_one();
        }
    }

    /// Report the cursor to `link` for as long as this lives. `area` is where the client's
    /// display is on the Windows desktop.
    /// Report the cursor to `link` (the client draws it), or draw it into a picture through
    /// `drawn`, or both. When `vdd_monitor` is set, IddCx hardware-cursor visibility from the
    /// display driver gates out-of-band cursor reporting so software-composited cursors are
    /// never drawn twice.
    pub fn start(link: Option<Link>, area: Arc<Mutex<Area>>, drawn: Option<Arc<Drawn>>, vdd_monitor: Option<u32>) -> std::io::Result<Self> {
        let wake = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let wake_thread = wake.clone();
        let thread = std::thread::Builder::new().name("cursor".into()).spawn(move || {
            // The image last sent, by Windows' handle for it.
            let mut images = shape_cache::ShapeCache::default();
            let mut sent = None::<CursorShape>;
            let mut failed = false;
            let mut vdd = vdd_monitor.map(VddCursor::new);
            loop {
                {
                    let (lock, _) = &*wake_thread;
                    if lock.lock().unwrap().0 {
                        break;
                    }
                }
                // The cursor of the desktop that takes input (the sign-in screen's too, for a
                // host the service started). Fast thread-desktop check avoids OpenInputDesktop +
                // CloseDesktop churn at up to 2000 Hz during mouse movement.
                let _ = crate::desk::follow_for_input();
                let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
                let before = link.as_ref().and_then(Link::cursor_motion);
                // SAFETY: `info` is sized as the call wants.
                let result = unsafe { GetCursorInfo(&mut info) };
                let after = link.as_ref().and_then(Link::cursor_motion);
                match result {
                    Ok(()) => {
                        // The core skips unstable visible samples on tracked links.
                        let motion = before.filter(|&id| after == Some(id));
                        let vdd_hw = vdd.as_mut().and_then(VddCursor::hw_visible);
                        let showing = info.flags.0 & CURSOR_SHOWING.0 != 0;
                        let hw_showing = combine_visibility(showing, vdd_hw);
                        let handle = hw_showing.then_some(info.hCursor.0 as isize);
                        if let Some(shape) = images.read(handle, Instant::now(), || shape(HICON(info.hCursor.0))) {
                            // Another handle isn't always another image. Seen with a viewer
                            // running on the desktop it shows: it wears the image it is sent
                            // as a cursor of its own making, which comes back here under a new
                            // handle, and sending that on went round 250 times a second.
                            if sent.as_ref() != Some(&shape) {
                                if let Some(link) = &link {
                                    link.cursor_shape(shape.clone());
                                }
                                if let Some(d) = &drawn {
                                    let s2 = shape.clone();
                                    d.changed(|p| {
                                        p.shape = Some(s2);
                                        p.shape_serial += 1;
                                        true
                                    });
                                }
                                sent = Some(shape);
                            }
                        }
                        let a = *area.lock().unwrap();
                        let (x, y, os_visible) = position_on(&info, a);
                        let visible = combine_visibility(os_visible, vdd_hw);
                        if !visible && sent.as_ref().is_none_or(|s| s.width > 0 || s.height > 0) {
                            images = shape_cache::ShapeCache::default();
                            let empty = CursorShape { width: 0, height: 0, hot_x: 0, hot_y: 0, rgba: Vec::new() };
                            if let Some(link) = &link {
                                link.cursor_shape(empty.clone());
                            }
                            sent = Some(empty);
                        }
                        if let Some(link) = &link {
                            link.cursor_at_motion(x, y, visible, motion);
                        }
                        if let Some(d) = &drawn {
                            let (hx, hy) = sent.as_ref().map_or((0, 0), |s| (s.hot_x, s.hot_y));
                            let (cx, cy) = (info.ptScreenPos.x - a.left - hx, info.ptScreenPos.y - a.top - hy);
                            d.changed(|p| {
                                let moved = (p.x, p.y, p.visible) != (cx, cy, visible);
                                (p.x, p.y, p.visible) = (cx, cy, visible);
                                moved
                            });
                        }
                    }
                    // The desktop isn't the user's just now (a permission prompt, the lock
                    // screen), or this isn't the desktop's session.
                    Err(e) => {
                        images = shape_cache::ShapeCache::default();
                        if !std::mem::replace(&mut failed, true) {
                            tracing::warn!("Windows wouldn't say where the cursor is ({e}). Said once.");
                        }
                        if let Some(link) = &link {
                            link.cursor_at_motion(0.0, 0.0, false, None);
                        }
                        if let Some(d) = &drawn {
                            d.changed(|p| std::mem::replace(&mut p.visible, false));
                        }
                    }
                }
                // Wake immediately on injected pointer input, or poll at 250 Hz while idle;
                // the core sends a position only when it changed.
                let (lock, cvar) = &*wake_thread;
                let mut state = lock.lock().unwrap();
                if !state.0 && !state.1 {
                    let (g, _) = cvar.wait_timeout(state, Duration::from_millis(4)).unwrap();
                    state = g;
                }
                if state.0 {
                    break;
                }
                state.1 = false;
            }
        })?;
        Ok(Self { wake, thread: Some(thread) })
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.wake;
        if let Ok(mut state) = lock.lock() {
            state.0 = true;
            cvar.notify_one();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A bitmap's pixels as 32-bit BGRA rows from the top, and its size.
fn pixels(bitmap: HBITMAP) -> Option<(Vec<u8>, u32, u32)> {
    // SAFETY: GDI calls as documented; the buffer is `width * height * 4` bytes as asked for.
    unsafe {
        let mut b = BITMAP::default();
        if GetObjectW(HGDIOBJ(bitmap.0), size_of::<BITMAP>() as i32, Some(&mut b as *mut BITMAP as *mut _)) == 0 || b.bmWidth <= 0 || b.bmHeight <= 0 {
            return None;
        }
        let (width, height) = (b.bmWidth as u32, b.bmHeight as u32);
        let mut info = BITMAPINFO {
            // A negative height asks for rows from the top.
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: b.bmWidth, biHeight: -b.bmHeight, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut out = vec![0u8; (width * height * 4) as usize];
        let dc = GetDC(None);
        let rows = GetDIBits(dc, bitmap, 0, height, Some(out.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (rows as u32 == height).then_some((out, width, height))
    }
}

/// Pixels of a cursor that invert what is under them (the text cursor is made of nothing
/// else) can't be said in RGBA, and nobody else draws them: the driver keeps the cursor out of
/// the frames. They become black with a white edge one pixel wide, which shows on anything.
fn stand_in(rgba: &mut [u8], width: u32, height: u32, inverting: &[bool]) {
    let (w, h) = (width as usize, height as usize);
    for i in (0..w * h).filter(|i| inverting[*i]) {
        rgba[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
    }
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let beside = (x > 0 && inverting[i - 1]) || (x + 1 < w && inverting[i + 1]) || (y > 0 && inverting[i - w]) || (y + 1 < h && inverting[i + w]);
            if beside && !inverting[i] && rgba[i * 4 + 3] == 0 {
                rgba[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
}

/// A cursor's image as the client wants it: RGBA with the colours already multiplied by the
/// alpha. `None`: it couldn't be read.
fn shape(cursor: HICON) -> Option<CursorShape> {
    let mut info = ICONINFO::default();
    // SAFETY: `info` is live; the two bitmaps it returns are ours to delete.
    unsafe { GetIconInfo(cursor, &mut info) }.ok()?;
    let has_colour = !info.hbmColor.is_invalid();
    let colour = has_colour.then(|| pixels(info.hbmColor)).flatten();
    let mask = (!info.hbmMask.is_invalid()).then(|| pixels(info.hbmMask)).flatten();
    // SAFETY: as said above.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
    }
    let (hot_x, hot_y) = (info.xHotspot as i32, info.yHotspot as i32);
    // A one-bit mask read as 32-bit pixels: a set bit comes out white.
    let set = |m: &[u8], i: usize| m[i * 4] != 0;
    let (kind, made) = match (colour, mask) {
        (Some((mut bgra, width, height)), mask) => {
            let n = (width * height) as usize;
            let alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
            if !alpha {
                // An old-style colour cursor: the mask says where it is see-through. A pixel
                // that is both masked out and coloured inverts what is under it.
                let (m, ..) = mask.filter(|(_, w, h)| (*w, *h) == (width, height))?;
                let inverting: Vec<bool> = (0..n).map(|i| set(&m, i) && bgra[i * 4..i * 4 + 3] != [0, 0, 0]).collect();
                for i in 0..n {
                    bgra[i * 4 + 3] = if set(&m, i) { 0 } else { 255 };
                }
                if inverting.contains(&true) {
                    tracing::debug!(width, height, "cursor: colour with inverting pixels, sent as black edged with white");
                    stand_in(&mut bgra, width, height, &inverting);
                }
            }
            // To RGBA, colours multiplied by alpha (Windows keeps them unmultiplied).
            for p in bgra.chunks_exact_mut(4) {
                let a = p[3] as u32;
                let mul = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                (p[0], p[1], p[2]) = (mul(p[2]), mul(p[1]), mul(p[0]));
            }
            (if alpha { "colour with alpha" } else { "colour with a mask" }, CursorShape { width, height, hot_x, hot_y, rgba: bgra })
        }
        (None, Some((m, width, double))) if !has_colour => {
            // A black-and-white cursor: the upper half of the bitmap is the mask, the lower
            // half the picture. Masked out and white means "invert".
            let height = double / 2;
            let n = (width * height) as usize;
            if m.len() < n * 8 || height == 0 {
                return None;
            }
            let inverting: Vec<bool> = (0..n).map(|i| set(&m, i) && set(&m, n + i)).collect();
            let mut rgba = vec![0u8; n * 4];
            for i in 0..n {
                if !set(&m, i) {
                    let v = if set(&m, n + i) { 255 } else { 0 };
                    rgba[i * 4..i * 4 + 4].copy_from_slice(&[v, v, v, 255]);
                }
            }
            if inverting.contains(&true) {
                tracing::debug!(width, height, "cursor: black and white with inverting pixels, sent as black edged with white");
                stand_in(&mut rgba, width, height, &inverting);
            }
            ("black and white", CursorShape { width, height, hot_x, hot_y, rgba })
        }
        // A failed colour read does not turn its single-height mask into
        // the double-height picture of a monochrome cursor.
        (None, _) => return None,
    };
    tracing::debug!(width = made.width, height = made.height, hot_x, hot_y, "cursor: {kind}");
    Some(made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::POINT;

    #[test]
    fn cursor_position_uses_visible_pixels_of_the_current_display() {
        let area = Area { left: -8, top: 10, width: 8, height: 4 };
        let at = |x, y| CURSORINFO { flags: CURSOR_SHOWING, ptScreenPos: POINT { x, y }, ..Default::default() };
        assert_eq!(position_on(&at(-8, 10), area), (0.0, 0.0, true));
        assert_eq!(position_on(&at(-1, 13), area), (0.875, 0.75, true));
        for (x, y) in [(-9, 10), (-8, 9), (0, 10), (-8, 14)] {
            assert!(!position_on(&at(x, y), area).2);
        }
        let hidden = CURSORINFO { ptScreenPos: POINT { x: -4, y: 12 }, ..Default::default() };
        assert!(!position_on(&hidden, area).2);
        assert!(!position_on(&at(-8, 10), Area { width: 0, ..area }).2);
    }

    #[test]
    fn combine_visibility_hides_when_driver_reports_software_cursor() {
        assert!(combine_visibility(true, None));
        assert!(combine_visibility(true, Some(true)));
        assert!(!combine_visibility(true, Some(false)));
        assert!(!combine_visibility(false, Some(true)));
        assert!(!combine_visibility(false, None));
    }
}
