//! What the view asks of Windows itself: its window's buttons and size (Reactor has none of
//! those for a window in a session, whose title bar is the pill), whether it runs from a package,
//! and a note when it can't start.

use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::*;

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

pub fn minimise(h: isize) {
    // SAFETY: calls on our own window.
    unsafe {
        let _ = ShowWindow(hwnd(h), SW_MINIMIZE);
    }
}

/// Maximise, or back to its size if it is maximised.
pub fn maximise(h: isize) {
    // SAFETY: calls on our own window.
    unsafe {
        let _ = ShowWindow(hwnd(h), if IsZoomed(hwnd(h)).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
    }
}

/// Windows' own title bar on the window, or none (a session in a window: the pill is its title
/// bar, with the window's buttons). The frame for resizing stays, at the sides and the bottom:
/// see [`frame`] for the top.
pub fn caption(h: isize, show: bool) {
    // SAFETY: calls on our own window.
    unsafe {
        let style = GetWindowLongPtrW(hwnd(h), GWL_STYLE);
        let caption = WS_CAPTION.0 as isize;
        let new = if show { style | caption } else { style & !caption };
        if new != style {
            // Before the style: the frame is measured again as it changes.
            captionless(h, !show);
            SetWindowLongPtrW(hwnd(h), GWL_STYLE, new);
            let _ = SetWindowPos(hwnd(h), None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

thread_local! {
    /// The windows whose frame is watched ([`frame`]): the window, the procedure it had before,
    /// whether it is without its title bar now.
    static FRAMES: std::cell::RefCell<Vec<(isize, isize, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Say whether the window is without its title bar, watching its frame from the first time on.
fn captionless(h: isize, on: bool) {
    FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        if let Some(known) = frames.iter_mut().find(|f| f.0 == h) {
            known.2 = on;
            return;
        }
        // SAFETY: our own window, on its own thread; `frame` hands every message on to the
        // procedure that was there, and stays for the window's life.
        let before = unsafe { SetWindowLongPtrW(hwnd(h), GWLP_WNDPROC, frame as *const () as isize) };
        frames.push((h, before, on));
    });
}

/// The window's procedure while its frame is watched. A window with a frame for resizing and no
/// title bar is given a strip as high as that frame above its client area, which nobody paints:
/// a white line over the picture. So while there is no title bar there is none of Windows' own
/// frame at the top either, and the client area starts where the window does; the frame at the
/// sides and the bottom stays, for resizing (as the engine's own window does, `window.rs`).
unsafe extern "system" fn frame(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> windows::Win32::Foundation::LRESULT {
    let h = window.0 as isize;
    let Some((before, bare)) = FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        let at = frames.iter().position(|f| f.0 == h)?;
        let found = (frames[at].1, frames[at].2);
        if msg == WM_NCDESTROY {
            frames.remove(at);
        }
        Some(found)
    }) else {
        // SAFETY: passing the message on as it came.
        return unsafe { DefWindowProcW(window, msg, w, l) };
    };
    // SAFETY: `before` is the procedure the window had when this one was put in its place.
    let pass = || unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(before), window, msg, w, l) };
    if bare && msg == WM_NCCALCSIZE && w.0 != 0 {
        // SAFETY: with a true `w`, `l` is the address of Windows' own NCCALCSIZE_PARAMS.
        unsafe {
            let params = &mut *(l.0 as *mut NCCALCSIZE_PARAMS);
            let (left, top) = (params.rgrc[0].left, params.rgrc[0].top);
            let result = pass();
            // Maximised, Windows hangs the frame over the monitor's edge on every side: as far
            // at the top as it has just said for the left. (Not the system's metrics for the
            // frame: at 125 % they add up to a pixel more than the window hangs over, and that
            // pixel is a white line again.)
            params.rgrc[0].top = if IsZoomed(window).as_bool() { top + (params.rgrc[0].left - left).max(0) } else { top };
            return result;
        }
    }
    pass()
}

pub fn maximised(h: isize) -> bool {
    // SAFETY: a query on our own window.
    unsafe { IsZoomed(hwnd(h)).as_bool() }
}

/// Start moving the window with the mouse, from a press on the pill's words (its title bar
/// during a session).
pub fn drag(h: isize) {
    // SAFETY: the usual way to hand a press to the window's frame.
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(hwnd(h), WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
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

/// The scancode of a key Windows didn't give one for (made up by software).
pub fn scancode_of(vk: u32) -> u32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW};
    // SAFETY: a plain conversion.
    unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) }
}

/// Full screen's bar: a window of its own over the top of the full-screen window, that takes no
/// focus (the keyboard stays with the picture's window), is out of the taskbar and Alt+Tab, and
/// has no frame. Hidden until it is wanted.
pub fn bar_style(h: isize) {
    // SAFETY: calls on our own window.
    unsafe {
        let style = WS_POPUP.0 as isize;
        SetWindowLongPtrW(hwnd(h), GWL_STYLE, style);
        let ex = GetWindowLongPtrW(hwnd(h), GWL_EXSTYLE) | (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize;
        SetWindowLongPtrW(hwnd(h), GWL_EXSTYLE, ex);
        let _ = SetWindowPos(hwnd(h), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd(h), SW_HIDE);
    }
}

/// Bring the bar out at the top, in the middle of the full-screen window `full` (`rect`: its
/// left, top, width and height in pixels), `width` by `height` in the app's units, without taking
/// the keyboard from it.
pub fn bar_show(h: isize, full: isize, rect: [i32; 4], width: f64, height: f64) -> String {
    // SAFETY: calls on our own windows.
    unsafe {
        // Onto that monitor first, so that the window has the monitor's scale (and the content
        // with it) before it is given its size.
        let _ = SetWindowPos(hwnd(h), Some(HWND_TOPMOST), rect[0] + rect[2] / 2, rect[1], 0, 0, SWP_NOACTIVATE | SWP_NOSIZE);
        let scale = GetDpiForWindow(hwnd(h)).max(96) as f64 / 96.0;
        let w = ((width * scale).round() as i32).min(rect[2] - 16);
        let ht = (height * scale).round() as i32;
        let x = rect[0] + (rect[2] - w) / 2;
        let y = rect[1] + (8.0 * scale).round() as i32;
        let _ = SetWindowPos(hwnd(h), Some(HWND_TOPMOST), x, y, w, ht, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        // (The keyboard stays with the picture's window: this one takes no focus.)
        if GetForegroundWindow() == hwnd(h) && full != 0 {
            let _ = SetForegroundWindow(hwnd(full));
        }
        format!("at {x},{y}, {w}x{ht} px, {:.0} % scaling", scale * 100.0)
    }
}

/// Take the bar away, and give the keyboard back to the picture's window if the bar had it.
pub fn bar_hide(h: isize, full: isize) {
    // SAFETY: calls on our own windows.
    unsafe {
        let _ = ShowWindow(hwnd(h), SW_HIDE);
        if full != 0 && IsWindow(Some(hwnd(full))).as_bool() {
            let _ = SetForegroundWindow(hwnd(full));
        }
    }
}

/// Whether a flyout of this thread's is open: WinUI puts its menus in windows of their own.
pub fn popup_open(except: &[isize]) -> bool {
    use std::cell::Cell;
    unsafe extern "system" fn each(w: HWND, l: LPARAM) -> windows::core::BOOL {
        // SAFETY: `l` is the address of the state `popup_open` keeps alive through the call.
        let state = unsafe { &*(l.0 as *const (Cell<bool>, Vec<isize>)) };
        let mut name = [0u16; 128];
        // SAFETY: plain queries on a window of this thread.
        let (n, visible) = unsafe { (GetClassNameW(w, &mut name), IsWindowVisible(w).as_bool()) };
        let name = String::from_utf16_lossy(&name[..n.max(0) as usize]);
        if visible && name.contains("Popup") && !state.1.contains(&(w.0 as isize)) {
            state.0.set(true);
        }
        true.into()
    }
    let state = (Cell::new(false), except.to_vec());
    // SAFETY: the state outlives the enumeration, which runs on this thread.
    unsafe {
        let _ = EnumThreadWindows(windows::Win32::System::Threading::GetCurrentThreadId(), Some(each), LPARAM(&state as *const _ as isize));
    }
    state.0.get()
}
