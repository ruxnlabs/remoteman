//! Unified direct input through libei (EIS), for KDE/KWin.
//!
//! The portal's `Notify*` D-Bus calls hop through xdg-desktop-portal -> xdg-desktop-portal-kde
//! -> KWin, refuse absolute positions outside the initial 1920x1080 stream size, and send
//! touches without a terminating frame. Connecting a screenless remote-desktop session directly
//! to KWin's EIS server (`ConnectToEIS`) puts pointer motion (absolute and relative), buttons
//! (including atomic move+click frames), scroll, keyboard keys, and touches onto one ordered
//! Unix socket in KWin's own desktop regions. Only Unicode text (`NotifyKeyboardKeysym`) or
//! capabilities KWin did not attach fall back to the first session's portal D-Bus proxy.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use reis::ei;
use reis::event::{DeviceCapability, EiEvent, Region};
use zbus::zvariant::{OwnedFd, OwnedObjectPath, Value};
use zbus::{Connection, Proxy};

/// A device KWin lets us drive, while it does.
struct Live {
    device: ei::Device,
    rel_pointer: Option<ei::Pointer>,
    pointer: Option<ei::PointerAbsolute>,
    button: Option<ei::Button>,
    scroll: Option<ei::Scroll>,
    keyboard: Option<ei::Keyboard>,
    touch: Option<ei::Touchscreen>,
    /// For its regions: the monitors it covers.
    info: reis::event::Device,
    serial: u32,
}

#[derive(Default)]
struct State {
    devices: Vec<Live>,
}

/// The EIS connection; it ends with its session.
pub(crate) struct Eis {
    context: ei::Context,
    state: Arc<Mutex<State>>,
    session: OwnedObjectPath,
    conn: Connection,
}

impl Eis {
    /// Open a screenless remote-desktop session for keyboard, pointer and touchscreen, and
    /// connect it to KWin's EIS server.
    pub(crate) async fn open(conn: &Connection) -> Result<Self> {
        let session_token = super::kde::token();
        let created = super::kde::request(conn, super::kde::REMOTE, "CreateSession", |mut o| {
            o.insert("session_handle_token", Value::from(session_token));
            (o,)
        })
        .await?;
        let session: String = created.get("session_handle").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).context("no session handle")?;
        let session = OwnedObjectPath::try_from(session)?;
        let s = session.clone();
        // Keyboard (1), pointer (2) and touchscreen (4).
        super::kde::request(conn, super::kde::REMOTE, "SelectDevices", move |mut o| {
            o.insert("types", Value::from(7u32));
            (s, o)
        })
        .await?;
        let s = session.clone();
        super::kde::request(conn, super::kde::REMOTE, "Start", move |o| (s, "", o)).await.context("start the input session")?;
        let portal = Proxy::new(conn, super::kde::PORTAL, super::kde::PORTAL_PATH, super::kde::REMOTE).await?;
        let fd: OwnedFd = portal.call("ConnectToEIS", &(&session, HashMap::<&str, Value>::new())).await.context("connect to KWin's input server")?;
        let stream = UnixStream::from(std::os::fd::OwnedFd::from(fd));
        stream.set_nonblocking(true)?;
        let context = ei::Context::new(stream)?;
        let state = Arc::new(Mutex::new(State::default()));
        // The event stream isn't Send: it gets a thread and a runtime of its own, and ends
        // when KWin hangs up, which it does when the session closes.
        let (st, ctx) = (state.clone(), context.clone());
        let (said, hear) = tokio::sync::oneshot::channel::<Result<()>>();
        std::thread::Builder::new().name("eis".into()).spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async move {
                let shaken = tokio::time::timeout(Duration::from_secs(5), ctx.handshake_tokio("remoteman", ei::handshake::ContextType::Sender)).await;
                let mut events = match shaken {
                    Ok(Ok((_connection, events))) => events,
                    Ok(Err(e)) => return drop(said.send(Err(anyhow::anyhow!("the handshake with KWin's input server: {e}")))),
                    Err(_) => return drop(said.send(Err(anyhow::anyhow!("KWin's input server didn't answer")))),
                };
                let _ = said.send(Ok(()));
                read(&mut events, &st, &ctx).await;
            });
        })?;
        hear.await.context("the input thread ended")??;
        let eis = Self { context, state, session, conn: conn.clone() };
        // The devices come a moment after the handshake.
        for _ in 0..30 {
            if eis.state.lock().unwrap().devices.iter().any(|l| l.serial != 0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(eis)
    }

    /// Where on the desktop a point of `output` is, as fractions of it: KWin's region for that
    /// monitor, found by its name, or else by `fallback` (its place and size in the desktop's
    /// units).
    fn place(regions: &[Region], output: &str, fallback: (f64, f64, f64, f64), x: f32, y: f32) -> (f32, f32) {
        let (rx, ry, rw, rh) = regions
            .iter()
            .find(|r| r.mapping_id.as_deref() == Some(output))
            .or_else(|| regions.iter().find(|r| (r.x as f64 - fallback.0).abs() < 1.0 && (r.y as f64 - fallback.1).abs() < 1.0))
            .map_or(fallback, |r| (r.x as f64, r.y as f64, r.width as f64, r.height as f64));
        // Just inside the far edges: a region ends before x + width, while preserving the
        // rightmost/bottommost physical pixel on 2x and fractional HiDPI displays.
        let x = rx + (x.clamp(0.0, 1.0) as f64 * rw).min((rw - 0.01).max(0.0));
        let y = ry + (y.clamp(0.0, 1.0) as f64 * rh).min((rh - 0.01).max(0.0));
        (x as f32, y as f32)
    }

    /// Monotonic timestamp in microseconds (`CLOCK_MONOTONIC`) for `ei_device.frame()`.
    fn now() -> u64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid writable `libc::timespec`.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0
            && ts.tv_sec >= 0
            && ts.tv_nsec >= 0
        {
            (ts.tv_sec as u64)
                .saturating_mul(1_000_000)
                .saturating_add((ts.tv_nsec as u64) / 1_000)
        } else {
            0
        }
    }

    /// Flush all queued EIS frames to KWin in one socket write.
    pub(crate) fn flush(&self) {
        let _ = self.context.flush();
    }

    /// Move the pointer by `(dx, dy)` relative to its current position.
    pub(crate) fn pointer_by(&self, dx: f32, dy: f32) -> bool {
        self.pointer_by_inner(dx, dy, true)
    }

    /// Like [`Self::pointer_by`], leaving the EIS socket unflushed until [`Self::flush`].
    pub(crate) fn pointer_by_no_flush(&self, dx: f32, dy: f32) -> bool {
        self.pointer_by_inner(dx, dy, false)
    }

    fn pointer_by_inner(&self, dx: f32, dy: f32, flush: bool) -> bool {
        if dx == 0.0 && dy == 0.0 {
            return true;
        }
        let s = self.state.lock().unwrap();
        let Some(l) = s.devices.iter().find(|l| l.serial != 0 && l.rel_pointer.is_some()) else { return false };
        l.rel_pointer.as_ref().unwrap().motion_relative(dx, dy);
        l.device.frame(l.serial, Self::now());
        if flush {
            let _ = self.context.flush();
        }
        true
    }

    /// Move the pointer to a point of `output`. False if KWin gives us no device for it.
    pub(crate) fn pointer_to(&self, output: &str, fallback: (f64, f64, f64, f64), x: f32, y: f32) -> bool {
        self.pointer_to_inner(output, fallback, x, y, true)
    }

    /// Like [`Self::pointer_to`], leaving the EIS socket unflushed until [`Self::flush`].
    pub(crate) fn pointer_to_no_flush(&self, output: &str, fallback: (f64, f64, f64, f64), x: f32, y: f32) -> bool {
        self.pointer_to_inner(output, fallback, x, y, false)
    }

    fn pointer_to_inner(&self, output: &str, fallback: (f64, f64, f64, f64), x: f32, y: f32, flush: bool) -> bool {
        let s = self.state.lock().unwrap();
        let Some(l) = s.devices.iter().find(|l| l.serial != 0 && l.pointer.is_some()) else { return false };
        let (x, y) = Self::place(l.info.regions(), output, fallback, x, y);
        l.pointer.as_ref().unwrap().motion_absolute(x, y);
        l.device.frame(l.serial, Self::now());
        if flush {
            let _ = self.context.flush();
        }
        true
    }

    /// Press or release a mouse button (`linux/input-event-codes.h` code).
    pub(crate) fn button(&self, code: u32, down: bool) -> bool {
        self.button_inner(code, down, true)
    }

    /// Like [`Self::button`], leaving the EIS socket unflushed until [`Self::flush`].
    pub(crate) fn button_no_flush(&self, code: u32, down: bool) -> bool {
        self.button_inner(code, down, false)
    }

    fn button_inner(&self, code: u32, down: bool, flush: bool) -> bool {
        let s = self.state.lock().unwrap();
        let Some(l) = s.devices.iter().find(|l| l.serial != 0 && l.button.is_some()) else { return false };
        let state = if down { ei::button::ButtonState::Press } else { ei::button::ButtonState::Released };
        l.button.as_ref().unwrap().button(code, state);
        l.device.frame(l.serial, Self::now());
        if flush {
            let _ = self.context.flush();
        }
        true
    }

    /// Move the pointer to `(x, y)` on `output` and change button `code` in one atomic EIS frame
    /// when both capabilities share a device, or back-to-back in a single socket flush when KWin
    /// separates them across devices.
    pub(crate) fn button_at(&self, output: &str, fallback: (f64, f64, f64, f64), x: f32, y: f32, code: u32, down: bool) -> bool {
        self.button_at_inner(output, fallback, x, y, code, down, true)
    }

    /// Like [`Self::button_at`], leaving the EIS socket unflushed until [`Self::flush`].
    pub(crate) fn button_at_no_flush(&self, output: &str, fallback: (f64, f64, f64, f64), x: f32, y: f32, code: u32, down: bool) -> bool {
        self.button_at_inner(output, fallback, x, y, code, down, false)
    }

    fn button_at_inner(&self, output: &str, fallback: (f64, f64, f64, f64), x: f32, y: f32, code: u32, down: bool, flush: bool) -> bool {
        let s = self.state.lock().unwrap();
        let state = if down { ei::button::ButtonState::Press } else { ei::button::ButtonState::Released };
        let now = Self::now();
        if let Some(l) = s.devices.iter().find(|l| l.serial != 0 && l.pointer.is_some() && l.button.is_some()) {
            let (px, py) = Self::place(l.info.regions(), output, fallback, x, y);
            l.pointer.as_ref().unwrap().motion_absolute(px, py);
            l.button.as_ref().unwrap().button(code, state);
            l.device.frame(l.serial, now);
            if flush {
                let _ = self.context.flush();
            }
            return true;
        }
        let Some(p) = s.devices.iter().find(|l| l.serial != 0 && l.pointer.is_some()) else { return false };
        let Some(b) = s.devices.iter().find(|l| l.serial != 0 && l.button.is_some()) else { return false };
        let (px, py) = Self::place(p.info.regions(), output, fallback, x, y);
        p.pointer.as_ref().unwrap().motion_absolute(px, py);
        p.device.frame(p.serial, now);
        b.button.as_ref().unwrap().button(code, state);
        b.device.frame(b.serial, now);
        if flush {
            let _ = self.context.flush();
        }
        true
    }

    /// Smooth scroll in logical pixels; positive `dy` scrolls down (matching libei / Wayland).
    pub(crate) fn scroll(&self, dx: f32, dy: f32) -> bool {
        self.scroll_inner(dx, dy, true)
    }

    /// Like [`Self::scroll`], leaving the EIS socket unflushed until [`Self::flush`].
    pub(crate) fn scroll_no_flush(&self, dx: f32, dy: f32) -> bool {
        self.scroll_inner(dx, dy, false)
    }

    fn scroll_inner(&self, dx: f32, dy: f32, flush: bool) -> bool {
        if dx == 0.0 && dy == 0.0 {
            return true;
        }
        let s = self.state.lock().unwrap();
        let Some(l) = s.devices.iter().find(|l| l.serial != 0 && l.scroll.is_some()) else { return false };
        l.scroll.as_ref().unwrap().scroll(dx, dy);
        l.device.frame(l.serial, Self::now());
        if flush {
            let _ = self.context.flush();
        }
        true
    }

    /// Press or release a keyboard key (`linux/input-event-codes.h` evdev keycode).
    pub(crate) fn key(&self, code: u32, down: bool) -> bool {
        self.key_inner(code, down, true)
    }

    /// Like [`Self::key`], leaving the EIS socket unflushed until [`Self::flush`].
    pub(crate) fn key_no_flush(&self, code: u32, down: bool) -> bool {
        self.key_inner(code, down, false)
    }

    fn key_inner(&self, code: u32, down: bool, flush: bool) -> bool {
        let s = self.state.lock().unwrap();
        let Some(l) = s.devices.iter().find(|l| l.serial != 0 && l.keyboard.is_some()) else { return false };
        let state = if down { ei::keyboard::KeyState::Press } else { ei::keyboard::KeyState::Released };
        l.keyboard.as_ref().unwrap().key(code, state);
        l.device.frame(l.serial, Self::now());
        if flush {
            let _ = self.context.flush();
        }
        true
    }

    /// A touch going down, moving (`Some` place) or lifting (`None`).
    pub(crate) fn touch(&self, output: &str, fallback: (f64, f64, f64, f64), slot: u32, down: bool, at: Option<(f32, f32)>) -> bool {
        self.touch_inner(output, fallback, slot, down, at, true)
    }

    /// Like [`Self::touch`], leaving the EIS socket unflushed until [`Self::flush`].
    pub(crate) fn touch_no_flush(&self, output: &str, fallback: (f64, f64, f64, f64), slot: u32, down: bool, at: Option<(f32, f32)>) -> bool {
        self.touch_inner(output, fallback, slot, down, at, false)
    }

    fn touch_inner(&self, output: &str, fallback: (f64, f64, f64, f64), slot: u32, down: bool, at: Option<(f32, f32)>, flush: bool) -> bool {
        let s = self.state.lock().unwrap();
        let Some(l) = s.devices.iter().find(|l| l.serial != 0 && l.touch.is_some()) else { return false };
        let touch = l.touch.as_ref().unwrap();
        match at {
            Some((x, y)) => {
                let (x, y) = Self::place(l.info.regions(), output, fallback, x, y);
                if down { touch.down(slot, x, y) } else { touch.motion(slot, x, y) }
            }
            None => touch.up(slot),
        }
        l.device.frame(l.serial, Self::now());
        if flush {
            let _ = self.context.flush();
        }
        true
    }

    pub(crate) async fn close(self) {
        if let Ok(s) = Proxy::new(&self.conn, super::kde::PORTAL, self.session.as_str(), "org.freedesktop.portal.Session").await {
            let _ = s.call::<_, _, ()>("Close", &()).await;
        }
    }
}

/// Follow KWin's input server: take the devices it offers and keep track of which we may use.
async fn read(events: &mut reis::tokio::EiConvertEventStream, state: &Mutex<State>, ctx: &ei::Context) {
    let mut sequence = 0;
    while let Some(Ok(event)) = events.next().await {
        let mut s = state.lock().unwrap();
        match event {
            EiEvent::SeatAdded(e) => e.seat.bind_capabilities(
                DeviceCapability::Pointer
                    | DeviceCapability::PointerAbsolute
                    | DeviceCapability::Button
                    | DeviceCapability::Scroll
                    | DeviceCapability::Keyboard
                    | DeviceCapability::Touch,
            ),
            EiEvent::DeviceAdded(e) => {
                let d = &e.device;
                let rel_pointer: Option<ei::Pointer> = d.interface();
                let pointer: Option<ei::PointerAbsolute> = d.interface();
                let button: Option<ei::Button> = d.interface();
                let scroll: Option<ei::Scroll> = d.interface();
                let keyboard: Option<ei::Keyboard> = d.interface();
                let touch: Option<ei::Touchscreen> = d.interface();
                if rel_pointer.is_some()
                    || pointer.is_some()
                    || button.is_some()
                    || scroll.is_some()
                    || keyboard.is_some()
                    || touch.is_some()
                {
                    tracing::debug!(name = ?d.name(), regions = ?d.regions(), "an input device of KWin's");
                    s.devices.push(Live {
                        device: d.device().clone(),
                        rel_pointer,
                        pointer,
                        button,
                        scroll,
                        keyboard,
                        touch,
                        info: d.clone(),
                        serial: 0,
                    });
                }
            }
            EiEvent::DeviceResumed(e) => {
                if let Some(l) = s.devices.iter_mut().find(|l| &l.device == e.device.device()) {
                    l.serial = e.serial;
                    sequence += 1;
                    l.device.start_emulating(e.serial, sequence);
                    tracing::info!(
                        name = ?l.info.name(),
                        pointer_rel = l.rel_pointer.is_some(),
                        pointer_abs = l.pointer.is_some(),
                        button = l.button.is_some(),
                        scroll = l.scroll.is_some(),
                        keyboard = l.keyboard.is_some(),
                        touch = l.touch.is_some(),
                        regions = l.info.regions().len(),
                        "EIS device resumed"
                    );
                }
            }
            EiEvent::DevicePaused(e) => {
                if let Some(l) = s.devices.iter_mut().find(|l| &l.device == e.device.device()) {
                    l.serial = 0;
                }
            }
            EiEvent::DeviceRemoved(e) => s.devices.retain(|l| &l.device != e.device.device()),
            EiEvent::Disconnected(_) => {
                s.devices.clear();
                break;
            }
            _ => {}
        }
        let _ = ctx.flush();
    }
    state.lock().unwrap().devices.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(x: u32, y: u32, width: u32, height: u32, scale: f32, mapping_id: Option<&str>) -> Region {
        Region { x, y, width, height, scale, mapping_id: mapping_id.map(str::to_owned) }
    }

    #[test]
    fn place_clamps_hidpi_edges_strictly_inside_region() {
        // 3840x2160 physical at 2x HiDPI = 1920x1080 logical region offset at (1920, 0).
        let regions = [
            region(0, 0, 1920, 1080, 1.0, Some("DP-1")),
            region(1920, 0, 1920, 1080, 2.0, Some("Virtual-1")),
        ];
        let fallback = (0.0, 0.0, 1920.0, 1080.0);

        let (x0, y0) = Eis::place(&regions, "Virtual-1", fallback, 0.0, 0.0);
        assert_eq!((x0, y0), (1920.0, 0.0));

        // Near-1.0 fraction targeting the last physical pixel on a 2x HiDPI display:
        // 3839.5 / 3840.0 = 0.9998698 -> logical 1919.75 inside [1920, 3840).
        let last_phys = 3839.5f32 / 3840.0f32;
        let (xp, yp) = Eis::place(&regions, "Virtual-1", fallback, last_phys, 2159.5 / 2160.0);
        assert!(xp > 1920.0 + 1919.5 && xp < 3840.0, "expected last physical pixel preserved, got {xp}");
        assert!(yp > 1079.5 && yp < 1080.0, "expected bottom physical pixel preserved, got {yp}");

        // Exact 1.0 and out-of-range coordinates stay strictly below rx + rw / ry + rh.
        for v in [1.0f32, 1.5] {
            let (xe, ye) = Eis::place(&regions, "Virtual-1", fallback, v, v);
            assert!((3839.98..3840.0).contains(&xe), "x edge out of range: {xe}");
            assert!((1079.98..1080.0).contains(&ye), "y edge out of range: {ye}");
        }

        // Negative values clamp to region origin.
        let (xn, yn) = Eis::place(&regions, "Virtual-1", fallback, -0.5, -1.0);
        assert_eq!((xn, yn), (1920.0, 0.0));
    }

    #[test]
    fn place_matches_fallback_and_handles_zero_sized_region() {
        let regions = [region(2560, 100, 1280, 720, 1.5, None)];
        let (x, y) = Eis::place(&regions, "Virtual-unknown", (2560.0, 100.0, 1280.0, 720.0), 0.5, 0.5);
        assert_eq!((x, y), (3200.0, 460.0));

        // Zero-sized fallback doesn't underflow below rx/ry.
        let (zx, zy) = Eis::place(&[], "Virtual-1", (100.0, 200.0, 0.0, 0.0), 1.0, 1.0);
        assert_eq!((zx, zy), (100.0, 200.0));
    }

    #[test]
    fn now_uses_clock_monotonic_microseconds() {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid writable `libc::timespec`.
        assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) }, 0);
        let expected = (ts.tv_sec as u64) * 1_000_000 + (ts.tv_nsec as u64) / 1_000;
        let a = Eis::now();
        let b = Eis::now();
        assert!(b >= a, "CLOCK_MONOTONIC moved backwards: {a} -> {b}");
        assert!(a >= expected, "Eis::now() ({a}) behind CLOCK_MONOTONIC ({expected})");
        assert!(a.saturating_sub(expected) < 5_000_000, "Eis::now() ({a}) diverged from CLOCK_MONOTONIC ({expected})");
    }
}
