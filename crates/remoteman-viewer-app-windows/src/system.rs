//! What the view asks of Windows itself: its window's size when the engine wants room for a
//! picture, where the window was last (kept in the state folder, and put back at the next start),
//! whether it runs from a package, and a note when it can't start.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, MonitorFromRect, MonitorFromWindow};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

pub fn maximised(h: isize) -> bool {
    // SAFETY: a query on our own window.
    unsafe { IsZoomed(hwnd(h)).as_bool() }
}

/// Maximise, or back to its size if it is maximised.
pub fn toggle_maximised(h: isize) {
    // SAFETY: calls on our own window.
    unsafe {
        let _ = ShowWindow(hwnd(h), if IsZoomed(hwnd(h)).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
    }
}

/// The window's scale (pixels to the app's units).
pub fn scale(h: isize) -> f64 {
    // SAFETY: a query on our own window.
    unsafe { GetDpiForWindow(hwnd(h)).max(96) as f64 / 96.0 }
}

/// Make the window's client area this large (in the app's units), about where it is and all of
/// it on its monitor; not while it is maximised.
pub fn resize_client(h: isize, w: f64, hh: f64) {
    if h == 0 || maximised(h) {
        return;
    }
    let k = scale(h);
    // SAFETY: calls on our own window with structures that live through each call.
    unsafe {
        let (mut now, mut client) = (RECT::default(), RECT::default());
        let _ = GetWindowRect(hwnd(h), &mut now);
        let _ = GetClientRect(hwnd(h), &mut client);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromWindow(hwnd(h), MONITOR_DEFAULTTONEAREST), &mut info);
        let work = info.rcWork;
        let (fw, fh) = ((now.right - now.left) - client.right, (now.bottom - now.top) - client.bottom);
        let (w, hh) = (((w * k).round() as i32 + fw).min(work.right - work.left), ((hh * k).round() as i32 + fh).min(work.bottom - work.top));
        let cx = (now.left + now.right) / 2;
        let x = (cx - w / 2).clamp(work.left, (work.right - w).max(work.left));
        let y = now.top.clamp(work.top, (work.bottom - hh).max(work.top));
        let _ = SetWindowPos(hwnd(h), None, x, y, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Where the window is: its restored rectangle in pixels (as Windows keeps it for a window that
/// is maximised or minimised too) and whether it is maximised.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub rect: RECT,
    pub maximised: bool,
}

const PLACE_FILE: &str = "viewer-window";

impl Place {
    /// The window's place now.
    pub fn of(h: isize) -> Option<Self> {
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // SAFETY: a query on our own window.
        unsafe { GetWindowPlacement(hwnd(h), &mut p).ok()? };
        let minimised_from_max = p.showCmd == SW_SHOWMINIMIZED.0 as u32 && (p.flags.0 & WPF_RESTORETOMAXIMIZED.0) != 0;
        let r = p.rcNormalPosition;
        (r.right > r.left && r.bottom > r.top).then_some(Self { rect: r, maximised: p.showCmd == SW_SHOWMAXIMIZED.0 as u32 || minimised_from_max })
    }

    /// The place kept in the state folder, if it is on a monitor that is still there.
    pub fn load(folder: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(folder.join(PLACE_FILE)).ok()?;
        let n: Vec<i32> = text.split_whitespace().filter_map(|w| w.parse().ok()).collect();
        let [l, t, r, b, m] = n[..] else { return None };
        let place = Self { rect: RECT { left: l, top: t, right: r, bottom: b }, maximised: m != 0 };
        // Not if the monitor it was on is gone (or the rectangle is nonsense).
        // SAFETY: a plain query.
        let on = unsafe { !MonitorFromRect(&place.rect, MONITOR_DEFAULTTONULL).is_invalid() };
        (on && r - l >= 320 && b - t >= 240).then_some(place)
    }

    pub fn save(&self, folder: &Path) {
        let r = self.rect;
        let _ = std::fs::create_dir_all(folder);
        let _ = std::fs::write(folder.join(PLACE_FILE), format!("{} {} {} {} {}\n", r.left, r.top, r.right, r.bottom, self.maximised as u8));
    }

    /// From the command line: `--pos` in pixels, `--window` in the app's units on that monitor.
    pub fn given(pos: (i32, i32), size: (f32, f32)) -> Self {
        let k = monitor_scale(pos);
        let (w, h) = ((size.0 * k).round() as i32, (size.1 * k).round() as i32);
        Self { rect: RECT { left: pos.0, top: pos.1, right: pos.0 + w, bottom: pos.1 + h }, maximised: false }
    }

    /// The monitor it is on: its left and top corner in pixels and its scale.
    pub fn monitor(&self) -> (i32, i32, f32) {
        // SAFETY: plain queries with structures that live through each call.
        unsafe {
            let m = MonitorFromRect(&self.rect, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(m, &mut info);
            let (mut dx, mut dy) = (96u32, 96u32);
            let k = if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx >= 48 { dx as f32 / 96.0 } else { 1.0 };
            (info.rcMonitor.left, info.rcMonitor.top, k)
        }
    }

    /// Put the window there and show it (maximised if it was).
    pub fn apply(&self, h: isize) {
        let p = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            showCmd: if self.maximised { SW_SHOWMAXIMIZED.0 as u32 } else { SW_SHOWNORMAL.0 as u32 },
            rcNormalPosition: self.rect,
            ..Default::default()
        };
        // SAFETY: calls on our own window with a structure that lives through the call.
        unsafe {
            let _ = SetWindowPlacement(hwnd(h), &p);
            let _ = SetForegroundWindow(hwnd(h));
        }
    }
}

/// The scale of the monitor at this point.
fn monitor_scale(at: (i32, i32)) -> f32 {
    // SAFETY: plain queries.
    unsafe {
        let m = MonitorFromPoint(POINT { x: at.0, y: at.1 }, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx >= 48 { dx as f32 / 96.0 } else { 1.0 }
    }
}

/// The package's own data folder (`LocalState`) when this runs from an MSIX package, as
/// `ApplicationData.Current.LocalFolder` has it.
pub fn package_folder() -> Option<PathBuf> {
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
    let mut length = 0u32;
    // SAFETY: the first call asks for the length; the buffer is as long as said.
    unsafe {
        // 15700, APPMODEL_ERROR_NO_PACKAGE: not packaged.
        if GetCurrentPackageFamilyName(&mut length, None).0 == 15700 || length == 0 {
            return None;
        }
        let mut name = vec![0u16; length as usize];
        if GetCurrentPackageFamilyName(&mut length, Some(windows::core::PWSTR(name.as_mut_ptr()))).is_err() {
            return None;
        }
        let family = String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(name.len())]);
        let local = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(local).join("Packages").join(family).join("LocalState"))
    }
}

/// A line in `remoteman-crash.log` (in the package's folder, or the temporary folder).
pub fn crash_note(line: &str, packaged: bool) {
    let dir = if packaged { package_folder() } else { None }.unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("remoteman-crash.log")).and_then(|mut f| {
        use std::io::Write;
        writeln!(f, "{line}")
    });
}
