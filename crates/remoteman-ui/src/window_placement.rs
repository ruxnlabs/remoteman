//! Multi-monitor window placement helpers targeting the monitor under the user's cursor.

use std::path::Path;

use gpui::{App, Bounds, DisplayId, Pixels, Size, WindowBounds, point, px};

#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Monitor work area rectangle in physical screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkAreaPx {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WorkAreaPx {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(1)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(1)
    }
}

/// Computes `(x, y, width, height)` in physical pixels centered within `work` for a logical window size.
pub fn compute_centered_rect(
    work: WorkAreaPx,
    scale: f32,
    logical_w: f32,
    logical_h: f32,
) -> (i32, i32, i32, i32) {
    let safe_scale = if scale.is_finite() { scale.clamp(0.5, 4.0) } else { 1.0 };
    let work_w = work.width();
    let work_h = work.height();

    let max_w = ((work_w as f32) * 0.92).round() as i32;
    let max_h = ((work_h as f32) * 0.92).round() as i32;
    let min_w = 320.min(work_w);
    let min_h = 240.min(work_h);

    let raw_w = (logical_w.max(1.0) * safe_scale).round() as i32;
    let raw_h = (logical_h.max(1.0) * safe_scale).round() as i32;

    let w = raw_w.clamp(min_w, max_w.max(min_w)).min(work_w);
    let h = raw_h.clamp(min_h, max_h.max(min_h)).min(work_h);

    let x = work.left + (work_w - w) / 2;
    let y = work.top + (work_h - h) / 2;
    (x, y, w, h)
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
struct CursorMonitorInfo {
    monitor_left: i32,
    monitor_top: i32,
    work: WorkAreaPx,
    scale: f32,
}

#[cfg(windows)]
fn query_cursor_monitor() -> Option<CursorMonitorInfo> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    // SAFETY: Plain Win32 structs and handles queried for the current cursor monitor.
    unsafe {
        let mut cursor = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut cursor) == 0 {
            return None;
        }
        let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return None;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) == 0 {
            return None;
        }
        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0 && dpi_x >= 48 {
            dpi_x as f32 / 96.0
        } else {
            1.0
        };
        Some(CursorMonitorInfo {
            monitor_left: info.rcMonitor.left,
            monitor_top: info.rcMonitor.top,
            work: WorkAreaPx {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            },
            scale,
        })
    }
}

/// Picks the display under the cursor (on Windows) and returns centered, work-area-clamped bounds.
pub fn centered_window_bounds(logical_size: Size<Pixels>, cx: &App) -> (Option<DisplayId>, Bounds<Pixels>) {
    #[cfg(windows)]
    if let Some(info) = query_cursor_monitor() {
        let target_origin_x = info.monitor_left as f32 / info.scale;
        let target_origin_y = info.monitor_top as f32 / info.scale;
        let display_id = cx
            .displays()
            .into_iter()
            .min_by(|a, b| {
                let da = (f32::from(a.bounds().origin.x) - target_origin_x).powi(2)
                    + (f32::from(a.bounds().origin.y) - target_origin_y).powi(2);
                let db = (f32::from(b.bounds().origin.x) - target_origin_x).powi(2)
                    + (f32::from(b.bounds().origin.y) - target_origin_y).powi(2);
                da.total_cmp(&db)
            })
            .map(|d| d.id());

        let max_logical_w = (info.work.width() as f32 * 0.92) / info.scale;
        let max_logical_h = (info.work.height() as f32 * 0.92) / info.scale;
        let clamped = Size::new(
            gpui::px(f32::from(logical_size.width).min(max_logical_w).max(320.0)),
            gpui::px(f32::from(logical_size.height).min(max_logical_h).max(240.0)),
        );
        return (display_id, Bounds::centered(display_id, clamped, cx));
    }

    (None, Bounds::centered(None, logical_size, cx))
}

/// Computes a responsive default logical window size for the given display work area.
///
/// Scales up comfortably on high-resolution / 4K displays while keeping at least `base_w × base_h`
/// (unless the work area itself is smaller) and staying within 92% of the work area.
pub fn default_window_size(work_w: f32, work_h: f32, base_w: f32, base_h: f32) -> (f32, f32) {
    let max_w = (work_w * 0.92).max(320.0f32.min(work_w));
    let max_h = (work_h * 0.92).max(240.0f32.min(work_h));
    let scaled_w = (work_w * 0.62).round().clamp(base_w, 2200.0);
    let scaled_h = (work_h * 0.68).round().clamp(base_h, 1400.0);
    (
        scaled_w.min(max_w).max(320.0f32.min(work_w)),
        scaled_h.min(max_h).max(240.0f32.min(work_h)),
    )
}

/// Picks the active/cursor display and returns centered bounds sized proportionally to that
/// display's visible work area (falling back to `base_size` if no display is available).
pub fn centered_default_window_bounds(base_size: Size<Pixels>, cx: &App) -> (Option<DisplayId>, Bounds<Pixels>) {
    #[cfg(windows)]
    if let Some(info) = query_cursor_monitor() {
        let work_w = info.work.width() as f32 / info.scale;
        let work_h = info.work.height() as f32 / info.scale;
        let (w, h) = default_window_size(work_w, work_h, f32::from(base_size.width), f32::from(base_size.height));
        return centered_window_bounds(Size::new(px(w), px(h)), cx);
    }

    if let Some(display) = cx.active_display().or_else(|| cx.primary_display()) {
        let vis = display.visible_bounds();
        let (w, h) = default_window_size(
            f32::from(vis.size.width),
            f32::from(vis.size.height),
            f32::from(base_size.width),
            f32::from(base_size.height),
        );
        let id = display.id();
        return (Some(id), Bounds::centered(Some(id), Size::new(px(w), px(h)), cx));
    }

    (None, Bounds::centered(None, base_size, cx))
}

const SAVED_BOUNDS_FILE: &str = "viewer-window";

fn is_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

fn pick_display_by_overlap(
    ox: f32,
    oy: f32,
    w: f32,
    h: f32,
    displays: &[(f32, f32, f32, f32)],
) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (i, &(dx, dy, dw, dh)) in displays.iter().enumerate() {
        let ix = (ox + w).min(dx + dw) - ox.max(dx);
        let iy = (oy + h).min(dy + dh) - oy.max(dy);
        if ix > 0.0 && iy > 0.0 {
            let area = ix * iy;
            if best.is_none_or(|(_, best_area)| area > best_area) {
                best = Some((i, area));
            }
        }
    }
    best.map(|(i, _)| i)
}

/// Persisted logical window bounds shared by the macOS and Linux viewers.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedWindowBounds {
    pub origin: Option<(f32, f32)>,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
    pub display: Option<String>,
}

impl SavedWindowBounds {
    /// Reads the current window bounds. When in fullscreen, GPUI returns the restore bounds so
    /// closing while fullscreen preserves the windowed size.
    pub fn from_window(window: &gpui::Window, cx: &App) -> Option<Self> {
        let (bounds, maximized) = match window.window_bounds() {
            WindowBounds::Maximized(b) => (b, true),
            WindowBounds::Windowed(b) | WindowBounds::Fullscreen(b) => (b, false),
        };
        let x = f32::from(bounds.origin.x);
        let y = f32::from(bounds.origin.y);
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        if !width.is_finite() || !height.is_finite() || width < 320.0 || height < 240.0 {
            return None;
        }
        let is_wayland = cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some();
        let origin = if (is_wayland && x == 0.0 && y == 0.0) || !x.is_finite() || !y.is_finite() {
            None
        } else {
            Some((x, y))
        };
        let display = window
            .display(cx)
            .and_then(|d| d.uuid().ok())
            .map(|u| u.to_string().to_ascii_lowercase());
        Some(Self { origin, width, height, maximized, display })
    }

    /// Formats the bounds as a single line (`ox oy w h max [display-uuid]`), using `-` when origin
    /// is omitted.
    pub fn format(&self) -> String {
        let (ox, oy) = match self.origin {
            Some((x, y)) => (format!("{x:.1}"), format!("{y:.1}")),
            None => ("-".to_owned(), "-".to_owned()),
        };
        match self.display.as_deref() {
            Some(id) => format!("{ox} {oy} {:.1} {:.1} {} {id}\n", self.width, self.height, u8::from(self.maximized)),
            None => format!("{ox} {oy} {:.1} {:.1} {}\n", self.width, self.height, u8::from(self.maximized)),
        }
    }

    /// Parses a line produced by [`Self::format`], rejecting invalid or tiny sizes.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split_whitespace();
        let ox = parts.next()?;
        let oy = parts.next()?;
        let width: f32 = parts.next()?.parse().ok()?;
        let height: f32 = parts.next()?.parse().ok()?;
        let max_raw: u8 = parts.next()?.parse().ok()?;
        let display = match parts.next() {
            None | Some("-") => None,
            Some(tok) if is_uuid(tok) => Some(tok.to_ascii_lowercase()),
            Some(_) => return None,
        };
        if parts.next().is_some() || !width.is_finite() || !height.is_finite() || width < 320.0 || height < 240.0 {
            return None;
        }
        let origin = match (ox, oy) {
            ("-", "-") => None,
            _ => {
                let x: f32 = ox.parse().ok()?;
                let y: f32 = oy.parse().ok()?;
                if !x.is_finite() || !y.is_finite() {
                    return None;
                }
                Some((x, y))
            }
        };
        Some(Self { origin, width, height, maximized: max_raw != 0, display })
    }

    pub fn load(dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(dir.join(SAVED_BOUNDS_FILE)).ok()?;
        Self::parse(&text)
    }

    pub fn save(&self, dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(dir.join(SAVED_BOUNDS_FILE), self.format());
    }

    /// Clamps these bounds to `visible`, keeping at least `min_size` (capped by `visible`) and
    /// centering when `origin` is `None`.
    pub fn clamp_to_visible(&self, visible: Bounds<Pixels>, min_size: (f32, f32)) -> Bounds<Pixels> {
        let vis_x = f32::from(visible.origin.x);
        let vis_y = f32::from(visible.origin.y);
        let vis_w = f32::from(visible.size.width).max(1.0);
        let vis_h = f32::from(visible.size.height).max(1.0);

        let w = self.width.max(min_size.0).min(vis_w).max(320.0f32.min(vis_w));
        let h = self.height.max(min_size.1).min(vis_h).max(240.0f32.min(vis_h));

        let (x, y) = match self.origin {
            Some((ox, oy)) => (
                ox.clamp(vis_x, (vis_x + vis_w - w).max(vis_x)),
                oy.clamp(vis_y, (vis_y + vis_h - h).max(vis_y)),
            ),
            None => (vis_x + (vis_w - w) / 2.0, vis_y + (vis_h - h) / 2.0),
        };
        Bounds::new(point(px(x), px(y)), Size::new(px(w), px(h)))
    }

    /// Resolves saved bounds against the currently connected displays. If a saved display UUID is
    /// present, restores directly to that display (or centers on the active/primary display if it
    /// is disconnected). Otherwise falls back to coordinate overlap (except on macOS, where GPUI
    /// uses display-local coordinates and zeroed display origins).
    pub fn resolve(self, cx: &App, min_size: (f32, f32)) -> Option<(Option<DisplayId>, WindowBounds)> {
        if !self.width.is_finite() || !self.height.is_finite() || self.width < 320.0 || self.height < 240.0 {
            return None;
        }
        let wrap = |b: Bounds<Pixels>| {
            if self.maximized { WindowBounds::Maximized(b) } else { WindowBounds::Windowed(b) }
        };
        if let Some(saved_uuid) = self.display.as_deref() {
            if let Some(display) = cx.displays().into_iter().find(|d| {
                d.uuid()
                    .ok()
                    .is_some_and(|u| u.to_string().eq_ignore_ascii_case(saved_uuid))
            }) {
                let b = self.clamp_to_visible(display.visible_bounds(), min_size);
                return Some((Some(display.id()), wrap(b)));
            }
        } else if let Some((ox, oy)) = self.origin {
            if cfg!(target_os = "macos") {
                if let Some(display) = cx.active_display().or_else(|| cx.primary_display()) {
                    let b = self.clamp_to_visible(display.visible_bounds(), min_size);
                    return Some((Some(display.id()), wrap(b)));
                }
            } else {
                let displays = cx.displays();
                let rects: Vec<(f32, f32, f32, f32)> = displays
                    .iter()
                    .map(|display| {
                        let db = display.bounds();
                        (
                            f32::from(db.origin.x),
                            f32::from(db.origin.y),
                            f32::from(db.size.width),
                            f32::from(db.size.height),
                        )
                    })
                    .collect();
                if let Some(idx) = pick_display_by_overlap(ox, oy, self.width, self.height, &rects) {
                    let display = &displays[idx];
                    let b = self.clamp_to_visible(display.visible_bounds(), min_size);
                    return Some((Some(display.id()), wrap(b)));
                }
            }
        }
        let centered = Self { origin: None, display: None, ..self };
        if let Some(display) = cx.active_display().or_else(|| cx.primary_display()) {
            let b = centered.clamp_to_visible(display.visible_bounds(), min_size);
            Some((Some(display.id()), wrap(b)))
        } else {
            let b = Bounds::centered(None, Size::new(px(centered.width), px(centered.height)), cx);
            Some((None, wrap(b)))
        }
    }
}

/// Moves and sizes a newly created GPUI window to the centered rect on the cursor's active monitor.
pub fn place_window_centered_on_cursor_monitor(window: &gpui::Window, logical_w: f32, logical_h: f32) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{HWND, RECT};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        let Some(info) = query_cursor_monitor() else {
            return;
        };
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd = win32.hwnd.get() as HWND;
        let (x, y, w, h) = compute_centered_rect(info.work, info.scale, logical_w, logical_h);

        // SAFETY: `hwnd` is a live window handle owned by this thread.
        unsafe {
            SetWindowPos(hwnd, std::ptr::null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            let mut got: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut got) != 0
                && (got.left != x
                    || got.top != y
                    || (got.right - got.left) != w
                    || (got.bottom - got.top) != h)
            {
                SetWindowPos(hwnd, std::ptr::null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (window, logical_w, logical_h);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SavedWindowBounds, WorkAreaPx, compute_centered_rect, default_window_size, pick_display_by_overlap,
    };
    use gpui::{Bounds, Size, point, px};

    #[test]
    fn centers_on_negative_multi_monitor_coordinates() {
        let display2 = WorkAreaPx { left: -3840, top: 0, right: 0, bottom: 2102 };
        let (x, y, w, h) = compute_centered_rect(display2, 1.5, 1160.0, 740.0);
        assert_eq!(w, 1740);
        assert_eq!(h, 1110);
        assert_eq!(x, -3840 + (3840 - 1740) / 2);
        assert_eq!(y, (2102 - 1110) / 2);
    }

    #[test]
    fn centers_on_negative_x_and_y_display() {
        let display3 = WorkAreaPx { left: -7680, top: -2030, right: -3840, bottom: 72 };
        let (x, y, w, h) = compute_centered_rect(display3, 2.0, 720.0, 680.0);
        assert_eq!(w, 1440);
        assert_eq!(h, 1360);
        assert_eq!(x, -7680 + (3840 - 1440) / 2);
        assert_eq!(y, -2030 + (2102 - 1360) / 2);
    }

    #[test]
    fn clamps_to_small_work_area() {
        let small = WorkAreaPx { left: 0, top: 0, right: 1000, bottom: 700 };
        let (x, y, w, h) = compute_centered_rect(small, 1.0, 1160.0, 740.0);
        assert_eq!(w, 920);
        assert_eq!(h, 644);
        assert!(x >= small.left && x + w <= small.right);
        assert!(y >= small.top && y + h <= small.bottom);
    }

    #[test]
    fn default_window_size_scales_with_display() {
        assert_eq!(default_window_size(1280.0, 720.0, 1180.0, 760.0), (1177.6, 662.4));
        assert_eq!(default_window_size(1440.0, 900.0, 1180.0, 760.0), (1180.0, 760.0));
        assert_eq!(default_window_size(1920.0, 1080.0, 1180.0, 760.0), (1190.0, 760.0));
        assert_eq!(default_window_size(2560.0, 1440.0, 1180.0, 760.0), (1587.0, 979.0));
        assert_eq!(default_window_size(3840.0, 2160.0, 1180.0, 760.0), (2200.0, 1400.0));
        assert_eq!(default_window_size(5120.0, 1440.0, 1180.0, 760.0), (2200.0, 979.0));
    }

    #[test]
    fn saved_window_bounds_round_trip_and_reject_invalid() {
        let with_origin = SavedWindowBounds {
            origin: Some((120.5, -40.0)),
            width: 1920.0,
            height: 1080.0,
            maximized: true,
            display: None,
        };
        assert_eq!(SavedWindowBounds::parse(&with_origin.format()), Some(with_origin));

        let no_origin = SavedWindowBounds {
            origin: None,
            width: 1600.0,
            height: 900.0,
            maximized: false,
            display: None,
        };
        assert_eq!(SavedWindowBounds::parse(&no_origin.format()), Some(no_origin));

        let uuid = "37d8832a-2d66-02ca-b9f7-8f30a301b230";
        let with_display = SavedWindowBounds {
            origin: Some((100.0, 200.0)),
            width: 2235.0,
            height: 1144.0,
            maximized: false,
            display: Some(uuid.to_owned()),
        };
        let formatted = with_display.format();
        assert_eq!(formatted, format!("100.0 200.0 2235.0 1144.0 0 {uuid}\n"));
        assert_eq!(SavedWindowBounds::parse(&formatted), Some(with_display.clone()));

        let upper = format!("100.0 200.0 2235.0 1144.0 0 {}\n", uuid.to_ascii_uppercase());
        assert_eq!(SavedWindowBounds::parse(&upper), Some(with_display));

        let dash_display = SavedWindowBounds::parse("100.0 200.0 1200.0 800.0 0 -");
        assert_eq!(
            dash_display,
            Some(SavedWindowBounds {
                origin: Some((100.0, 200.0)),
                width: 1200.0,
                height: 800.0,
                maximized: false,
                display: None,
            })
        );

        let legacy_five = SavedWindowBounds::parse("1217.0 753.0 2235.0 1144.0 0");
        assert_eq!(
            legacy_five,
            Some(SavedWindowBounds {
                origin: Some((1217.0, 753.0)),
                width: 2235.0,
                height: 1144.0,
                maximized: false,
                display: None,
            })
        );

        assert_eq!(SavedWindowBounds::parse("0 0 200 200 0"), None);
        assert_eq!(SavedWindowBounds::parse("- - 1200 800 0 extra"), None);
        assert_eq!(SavedWindowBounds::parse(&format!("- - 1200 800 0 {uuid} extra")), None);
        assert_eq!(SavedWindowBounds::parse("NaN 0 1200 800 0"), None);
        assert_eq!(SavedWindowBounds::parse("- 10 1200 800 0"), None);
        assert_eq!(SavedWindowBounds::parse("garbage"), None);
    }

    #[test]
    fn pick_display_by_overlap_prefers_first_on_tie() {
        let identical = [
            (0.0, 0.0, 3840.0, 2160.0),
            (0.0, 0.0, 3840.0, 2160.0),
            (0.0, 0.0, 3840.0, 2160.0),
        ];
        assert_eq!(pick_display_by_overlap(1217.0, 753.0, 2235.0, 1144.0, &identical), Some(0));

        let distinct = [
            (0.0, 0.0, 3840.0, 2160.0),
            (3840.0, 0.0, 3840.0, 2160.0),
            (7680.0, -2160.0, 3840.0, 2160.0),
        ];
        assert_eq!(pick_display_by_overlap(4000.0, 200.0, 1200.0, 800.0, &distinct), Some(1));
        assert_eq!(pick_display_by_overlap(3500.0, 200.0, 1200.0, 800.0, &distinct), Some(1));
        assert_eq!(pick_display_by_overlap(20000.0, 20000.0, 1200.0, 800.0, &distinct), None);
    }

    #[test]
    fn saved_window_bounds_clamps_and_centers() {
        let visible = Bounds::new(point(px(100.0), px(50.0)), Size::new(px(1920.0), px(1080.0)));

        let normal = SavedWindowBounds { origin: Some((200.0, 150.0)), width: 1400.0, height: 900.0, maximized: false, display: None };
        let b = normal.clamp_to_visible(visible, (720.0, 520.0));
        assert_eq!((f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)), (200.0, 150.0, 1400.0, 900.0));

        let offscreen = SavedWindowBounds { origin: Some((2500.0, 2000.0)), width: 1400.0, height: 900.0, maximized: false, display: None };
        let b = offscreen.clamp_to_visible(visible, (720.0, 520.0));
        assert_eq!((f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)), (620.0, 230.0, 1400.0, 900.0));

        let oversized = SavedWindowBounds { origin: Some((0.0, 0.0)), width: 3000.0, height: 2000.0, maximized: false, display: None };
        let b = oversized.clamp_to_visible(visible, (720.0, 520.0));
        assert_eq!((f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)), (100.0, 50.0, 1920.0, 1080.0));

        let centered = SavedWindowBounds { origin: None, width: 1200.0, height: 800.0, maximized: false, display: None };
        let b = centered.clamp_to_visible(visible, (720.0, 520.0));
        assert_eq!((f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)), (460.0, 190.0, 1200.0, 800.0));
    }
}
