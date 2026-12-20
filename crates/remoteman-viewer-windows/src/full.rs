//! Session video presentation for the GPUI app:
//!
//! - **Windowed & standard full screen**: a sibling borderless underlay window (`pane`,
//!   `WS_POPUP | WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT`)
//!   presenting a pure DirectComposition 10-bit/HDR video swap chain (`draw::Surface::Video`)
//!   positioned directly behind the GPUI window (`SetWindowPos(..., Some(host), ...)`). Because
//!   GPUI renders on `host` with a transparent premultiplied DirectComposition layer, GPUI's
//!   floating session pill, menus, figures, toasts, and dialogs composite cleanly above the
//!   video, and `host` owns all focus, window chrome, Snap Layouts, and overlay hit-testing.
//!   The `hosting` subclass on `host` synchronises the underlay's screen rect & Z-order and
//!   forwards non-overlay pointer, wheel, and raw hardware-scancode keyboard input directly to
//!   the remote computer.
//!
//! - **Variable refresh rate (VRR) full screen**: when VRR is enabled on a VRR-capable monitor
//!   with DXGI tearing support (`varies`), a dedicated top-level `WS_POPUP` window (`full`)
//!   presents into an HWND flip swap chain with `ALLOW_TEARING` (`draw::Surface::Full(hwnd, false)`).
//!   While GPUI's session overlay has nothing visible, `host` is hidden so `full` runs in pure
//!   hardware VRR / Independent Flip. When the pointer reaches the top edge or a menu, dialog,
//!   toast, or figures HUD is shown, `host` is shown transparently over `full` with the exact
//!   same GPUI session overlay, then hidden again once idle.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW, ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::app::{Msg, Screen};
use crate::engine::{Engine, engine};
use crate::stream::{pack, pack_scale};

pub(crate) struct Full {
    pub(crate) hwnd: isize,
    /// `true`: sibling underlay behind the GPUI window (windowed & standard full screen).
    /// `false`: dedicated top-level VRR full-screen window.
    pub(crate) child: bool,
    /// The underlay is shown (a session is active).
    shown: Cell<bool>,
    /// The monitor it covers (left, top, width, height), in pixels.
    pub(crate) rect: (i32, i32, i32, i32),
    /// Last reported client size (for `sized` dedup).
    last_size: Cell<(u32, u32)>,
    /// Last pointer position on VRR full-screen window.
    mouse: Cell<(i32, i32)>,
    arrow: HCURSOR,
    /// Whether this window is presenting with VRR (`Surface::Full`).
    varies: Cell<bool>,
    /// Whether the GPUI overlay `host` is currently shown over VRR full screen.
    vrr_overlay_shown: Cell<bool>,
}

/// Whether full screen presents on a dedicated tearing-capable HWND flip swap chain
/// (hardware VRR on a VRR monitor, or low-latency tearing flip when Gaming Mode is active).
pub(crate) fn varies(e: &Engine) -> bool {
    let Ok(app) = e.app.try_borrow() else { return false };
    let tearing = app.scene.tearing_allowed.load(Ordering::Relaxed);
    let range = *app.scene.vrr_range.lock().unwrap();
    let on = crate::features::FEATURES.variable_refresh && app.store.settings.variable_refresh;
    let vrr = crate::monitor::variable_refresh(on, true, range, tearing).0;
    let gaming_tear = app.scene.gaming_mode.load(Ordering::Relaxed) && tearing;
    vrr || gaming_tear
}

fn draw_into(e: &Engine, hwnd: isize, varies: bool) -> Result<std::thread::JoinHandle<()>> {
    let (gpu, scene, shot) = {
        let app = e.app.borrow();
        (app.gpu.clone(), app.scene.clone(), app.args.shot.clone())
    };
    struct SendHwnd(isize);
    let handle = SendHwnd(hwnd);
    let underlay = e.full.borrow().as_ref().is_some_and(|f| f.child && f.hwnd == hwnd);
    if underlay {
        say!("window: the session's video underlay presents through DirectComposition behind GPUI");
    } else {
        say!("full screen: presenting in a dedicated HWND flip swap chain for variable refresh (GPUI overlay on demand)");
    }
    crate::draw::start_on(
        gpu,
        scene,
        move || {
            let handle = handle;
            let hwnd = HWND(handle.0 as *mut _);
            if varies { crate::draw::Surface::Full(hwnd, false) } else { crate::draw::Surface::Video(hwnd) }
        },
        shot,
    )
}

/// In full screen, when the VRR switch (or monitor) changes how full screen should present:
/// transition cleanly between borderless GPUI+underlay full screen and dedicated VRR full screen.
pub(crate) fn follow_refresh(e: &Engine) {
    let is_fullscreen = e.app.try_borrow().is_ok_and(|a| a.fullscreen);
    if !is_fullscreen {
        return;
    }
    let now = varies(e);
    let current_vrr = e.full.borrow().as_ref().is_some_and(|f| !f.child && f.varies.get());
    if now == current_vrr {
        return;
    }
    if now {
        // Borderless host+underlay -> dedicated VRR full-screen window.
        let _ = enter_vrr(e);
    } else {
        // Dedicated VRR full-screen window -> borderless host+underlay.
        leave_vrr_to_borderless(e);
    }
}

impl Full {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    fn scale(&self) -> f32 {
        // SAFETY: plain DPI query on our own window.
        unsafe { GetDpiForWindow(self.hwnd()).max(96) as f32 / 96.0 }
    }
}

fn class() -> Result<windows::Win32::Foundation::HINSTANCE> {
    // SAFETY: a class whose name and procedure live as long as the process.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            lpszClassName: w!("remoteman-engine-full"),
            hIcon: LoadIconW(Some(instance.into()), windows::core::PCWSTR(1 as _)).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&class);
        Ok(instance.into())
    }
}

fn sized(e: &Engine, full: &Full, cw: u32, ch: u32) {
    if cw == 0 || ch == 0 {
        return;
    }
    let scale = if full.child {
        // SAFETY: plain DPI query on host window.
        unsafe { GetDpiForWindow(HWND(e.host.get() as *mut _)).max(96) as f32 / 96.0 }
    } else {
        full.scale()
    };
    let host = HWND(e.host.get() as *mut _);
    // SAFETY: plain query.
    let maximised = full.child && unsafe { IsZoomed(host).as_bool() };
    e.panel.set((0, 0, cw as i32, ch as i32));
    e.panel_scale.set((scale, scale));
    if full.child {
        let (mw, mh, hz, ..) = crate::window::monitor_of(host);
        if let Ok(mut app) = e.app.try_borrow_mut() {
            app.monitor = (mw, mh, hz);
        }
    }
    if let Ok(mut app) = e.app.try_borrow_mut() {
        app.scene.client_size.store(pack(cw, ch), Ordering::Relaxed);
        app.scene.panel_scale.store(pack_scale(1.0, 1.0), Ordering::Relaxed);
        app.resized(cw as f32 / scale, ch as f32 / scale, scale, maximised);
        app.scene.poke();
    }
}

/// Synchronise the sibling video underlay window (`pane`) to `host`'s screen client rect and place
/// it immediately behind `host` in Z-order.
fn sync_pane(e: &Engine, pane: &Full) {
    if !pane.child {
        return;
    }
    let host = HWND(e.host.get() as *mut _);
    if host.0.is_null() {
        return;
    }
    // SAFETY: Win32 window queries and positioning on our own windows on the UI thread.
    unsafe {
        let mut client = RECT::default();
        let ok = GetClientRect(host, &mut client).is_ok();
        let visible = ok && pane.shown.get() && IsWindowVisible(host).as_bool() && !IsIconic(host).as_bool() && client.right > 0 && client.bottom > 0;
        if !visible {
            let _ = SetWindowPos(pane.hwnd(), None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_HIDEWINDOW);
            return;
        }
        let mut origin = POINT { x: 0, y: 0 };
        let _ = ClientToScreen(host, &mut origin);
        let (cw, ch) = (client.right, client.bottom);
        let _ = SetWindowPos(
            pane.hwnd(),
            Some(host),
            origin.x,
            origin.y,
            cw,
            ch,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        );
        if pane.last_size.replace((cw as u32, ch as u32)) != (cw as u32, ch as u32) {
            sized(e, pane, cw as u32, ch as u32);
        }
    }
}

/// Create the sibling video underlay window behind the GPUI window and subclass `host` to
/// synchronise its position/Z-order and forward non-overlay session input.
pub(crate) fn pane(e: &Engine) -> Result<()> {
    if e.full.borrow().is_some() {
        return Ok(());
    }
    let host = HWND(e.host.get() as *mut _);
    let mut client = RECT::default();
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: Win32 calls with structures that live through each call; the windows are ours.
    let hwnd = unsafe {
        GetClientRect(host, &mut client)?;
        let _ = ClientToScreen(host, &mut origin);
        let instance = class()?;
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("remoteman-engine-full"),
            w!("remoteman: the session"),
            WS_POPUP,
            origin.x,
            origin.y,
            client.right.max(1),
            client.bottom.max(1),
            None,
            None,
            Some(instance),
            None,
        )
        .context("the session's video underlay")?
    };
    // SAFETY: a plain load.
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let full = Rc::new(Full {
        hwnd: hwnd.0 as isize,
        child: true,
        shown: Cell::new(false),
        rect: (origin.x, origin.y, client.right, client.bottom),
        last_size: Cell::new((0, 0)),
        mouse: Cell::new((-1, -1)),
        arrow,
        varies: Cell::new(false),
        vrr_overlay_shown: Cell::new(false),
    });
    *e.full.borrow_mut() = Some(full.clone());
    e.app.borrow_mut().panel = true;
    sized(e, &full, client.right.max(1) as u32, client.bottom.max(1) as u32);
    match draw_into(e, hwnd.0 as isize, false) {
        Ok(drawing) => *e.drawing.borrow_mut() = Some(drawing),
        Err(err) => {
            leave(e, false);
            return Err(err);
        }
    }
    // SAFETY: the app's window, on this thread. Re-installing the same subclass id updates cleanly.
    unsafe {
        let _ = SetWindowSubclass(host, Some(hosting), 0x524d50, 0);
    }
    show(e);
    Ok(())
}

/// Show the video underlay while the state is a session, and hide it otherwise.
pub(crate) fn show(e: &Engine) {
    let Some(pane) = e.full.try_borrow().ok().and_then(|f| f.clone()).filter(|f| f.child) else { return };
    let on = e.app.try_borrow().is_ok_and(|a| a.screen == Screen::Session && a.session.is_some());
    if pane.shown.replace(on) != on {
        say!("window: the session's video underlay {}", if on { "is shown behind GPUI" } else { "is hidden" });
    }
    sync_pane(e, &pane);
}

/// Save `host`'s windowed style and placement once before entering full screen.
fn save_host_placement(e: &Engine, host: HWND) {
    if e.before_full.borrow().is_some() {
        return;
    }
    // SAFETY: plain Win32 queries on our own window.
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongPtrW(host, GWL_STYLE) as u32);
        let mut place = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let _ = GetWindowPlacement(host, &mut place);
        *e.before_full.borrow_mut() = Some((style, place));
    }
}

/// Reshape `host` into a borderless window covering `r`.
fn set_host_borderless(host: HWND, r: RECT, show: bool) {
    // SAFETY: calls on our own top-level window.
    unsafe {
        let cur = GetWindowLongPtrW(host, GWL_STYLE) as u32;
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU).0;
        let next = (cur & !strip) | WS_POPUP.0;
        SetWindowLongPtrW(host, GWL_STYLE, next as isize);
        let flags = SWP_FRAMECHANGED | if show { SWP_SHOWWINDOW } else { SWP_NOACTIVATE | SWP_HIDEWINDOW };
        let _ = SetWindowPos(host, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, flags);
    }
}

/// Restore `host`'s saved windowed style and placement after leaving full screen.
fn restore_host_placement(e: &Engine, host: HWND) {
    let saved = e.before_full.borrow_mut().take();
    // SAFETY: calls on our own top-level window.
    unsafe {
        let _ = SetWindowPos(host, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        if let Some((style, place)) = saved {
            SetWindowLongPtrW(host, GWL_STYLE, style.0 as isize);
            let _ = SetWindowPlacement(host, &place);
            let _ = SetWindowPos(host, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_SHOWWINDOW);
        } else {
            let _ = ShowWindow(host, SW_SHOW);
        }
        let _ = SetForegroundWindow(host);
    }
}

/// Go full screen on the monitor the app's window is on.
pub(crate) fn enter(e: &Engine) -> Result<()> {
    if e.app.borrow().fullscreen {
        return Ok(());
    }
    let host = HWND(e.host.get() as *mut _);
    save_host_placement(e, host);
    if varies(e) {
        return enter_vrr(e);
    }
    let (.., r, _) = crate::window::monitor_of(host);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    e.release_keys();
    e.hold_pointer(false);
    set_host_borderless(host, r, true);
    e.app.borrow_mut().set_fullscreen(true);
    if let Some(pane) = e.full.borrow().clone().filter(|f| f.child) {
        sync_pane(e, &pane);
    }
    // SAFETY: plain focus on our own foreground window.
    unsafe {
        let _ = SetForegroundWindow(host);
        let _ = SetFocus(Some(host));
    }
    say!("full screen: borderless GPUI + video underlay ({w}x{h})");
    Ok(())
}

/// Dedicated top-level VRR full-screen window (`Surface::Full(hwnd, false)`), with `host` (GPUI)
/// shown transparently on demand whenever the overlay is visible.
fn enter_vrr(e: &Engine) -> Result<()> {
    if e.full.borrow().as_ref().is_some_and(|f| !f.child) {
        return Ok(());
    }
    let host = HWND(e.host.get() as *mut _);
    save_host_placement(e, host);
    let (.., r, _) = crate::window::monitor_of(host);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let (scene, title) = {
        let app = e.app.borrow();
        (app.scene.clone(), app.session.as_ref().map(|s| format!("{} - remoteman", s.target.name)).unwrap_or_else(|| "remoteman".into()))
    };
    e.release_keys();
    e.hold_pointer(false);
    e.stop_drawing(&scene);
    if let Some(old) = e.full.borrow_mut().take() {
        // SAFETY: our own window.
        unsafe {
            let _ = DestroyWindow(old.hwnd());
        }
    }
    // SAFETY: Win32 calls on our own windows.
    let hwnd = unsafe {
        let instance = class()?;
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("remoteman-engine-full"),
            &windows::core::HSTRING::from(title),
            WS_POPUP,
            r.left,
            r.top,
            w,
            h,
            None,
            None,
            Some(instance),
            None,
        )
        .context("the VRR full-screen window")?
    };
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let full = Rc::new(Full {
        hwnd: hwnd.0 as isize,
        child: false,
        shown: Cell::new(true),
        rect: (r.left, r.top, w, h),
        last_size: Cell::new((w as u32, h as u32)),
        mouse: Cell::new((-1, -1)),
        arrow,
        varies: Cell::new(true),
        vrr_overlay_shown: Cell::new(false),
    });
    *e.full.borrow_mut() = Some(full.clone());
    let scale = full.scale();
    {
        let mut app = e.app.borrow_mut();
        app.panel = true;
        app.set_fullscreen(true);
        app.scene.client_size.store(pack(w as u32, h as u32), Ordering::Relaxed);
        app.scene.panel_scale.store(pack_scale(1.0, 1.0), Ordering::Relaxed);
        app.resized(w as f32 / scale, h as f32 / scale, scale, false);
    }
    match draw_into(e, hwnd.0 as isize, true) {
        Ok(drawing) => *e.drawing.borrow_mut() = Some(drawing),
        Err(err) => {
            leave(e, true);
            return Err(err);
        }
    }
    // Keep `host` aligned with the monitor in borderless geometry, hidden while idle so VRR engages.
    set_host_borderless(host, r, false);
    // SAFETY: calls on our own windows.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
    sync_vrr_overlay(e);
    say!("full screen: VRR top-level window {w}x{h} at {:.0} % scaling (GPUI overlay on demand)", scale * 100.0);
    Ok(())
}

/// Switch from VRR full screen to borderless GPUI+underlay full screen while staying full screen.
fn leave_vrr_to_borderless(e: &Engine) {
    let Some(full) = e.full.borrow_mut().take() else { return };
    if full.child {
        *e.full.borrow_mut() = Some(full);
        return;
    }
    e.release_keys();
    e.hold_pointer(false);
    let scene = e.app.borrow().scene.clone();
    e.stop_drawing(&scene);
    // SAFETY: our own window.
    unsafe {
        let _ = DestroyWindow(full.hwnd());
    }
    let host = HWND(e.host.get() as *mut _);
    let (x, y, w, h) = full.rect;
    set_host_borderless(host, RECT { left: x, top: y, right: x + w, bottom: y + h }, true);
    // SAFETY: our own window.
    unsafe {
        let _ = SetWindowPos(host, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = SetForegroundWindow(host);
        let _ = SetFocus(Some(host));
    }
    if let Err(err) = pane(e) {
        say!("full screen: could not restore video underlay: {err:#}");
    }
}

/// Show or hide the transparent GPUI `host` window over the dedicated VRR full-screen window.
/// While hidden, `full` is the sole foreground window and engages hardware VRR / Independent Flip.
pub(crate) fn sync_vrr_overlay(e: &Engine) {
    let Some(full) = e.full.try_borrow().ok().and_then(|f| f.clone()).filter(|f| !f.child) else { return };
    let host = HWND(e.host.get() as *mut _);
    if host.0.is_null() {
        return;
    }
    let want = e.overlay_visible.get() && e.front();
    let was = full.vrr_overlay_shown.replace(want);
    if want == was {
        return;
    }
    let (x, y, w, h) = full.rect;
    // SAFETY: calls on our own windows on the UI thread.
    unsafe {
        if want {
            let _ = SetWindowPos(host, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
            if !e.overlay_forwarding.get() || e.overlay_bar.get().is_some() {
                let _ = SetForegroundWindow(host);
            }
        } else {
            let had_fg = GetForegroundWindow() == host;
            let _ = SetWindowPos(host, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_HIDEWINDOW);
            if had_fg {
                let _ = SetForegroundWindow(full.hwnd());
                let _ = SetFocus(Some(full.hwnd()));
            }
        }
    }
}

/// Back from full screen (`back = true`), or tearing everything down on app exit (`back = false`).
pub(crate) fn leave(e: &Engine, back: bool) {
    let host = HWND(e.host.get() as *mut _);
    if !back {
        if let Some(full) = e.full.borrow_mut().take() {
            e.release_keys();
            e.hold_pointer(false);
            let scene = e.app.borrow().scene.clone();
            e.stop_drawing(&scene);
            // SAFETY: our own window.
            unsafe {
                let _ = DestroyWindow(full.hwnd());
            }
        }
        return;
    }
    let is_vrr = e.full.borrow().as_ref().is_some_and(|f| !f.child);
    let was_full = e.app.borrow().fullscreen || is_vrr || e.before_full.borrow().is_some();
    if !was_full {
        return;
    }
    e.release_keys();
    e.hold_pointer(false);
    if is_vrr {
        if let Some(full) = e.full.borrow_mut().take() {
            let scene = e.app.borrow().scene.clone();
            e.stop_drawing(&scene);
            // SAFETY: our own window.
            unsafe {
                let _ = DestroyWindow(full.hwnd());
            }
        }
    }
    e.app.borrow_mut().set_fullscreen(false);
    restore_host_placement(e, host);
    if is_vrr {
        if let Err(err) = pane(e) {
            say!("full screen: the app's window can't show pictures again: {err:#}");
        }
    } else if let Some(pane) = e.full.borrow().clone().filter(|f| f.child) {
        sync_pane(e, &pane);
    }
    say!("full screen: left; back in the app's window");
}

/// The window's title (the session's), for the taskbar and Alt+Tab.
pub(crate) fn title(e: &Engine, title: &str) {
    if let Some(full) = e.full.borrow().as_ref().filter(|f| !f.child) {
        // SAFETY: our own window.
        unsafe {
            let _ = SetWindowTextW(full.hwnd(), &windows::core::HSTRING::from(title));
        }
    }
}

/// The cursor as it should be now, if the pointer is over the VRR full-screen window.
pub(crate) fn set_cursor(e: &Engine) {
    let Some(full) = e.full.borrow().as_ref().filter(|f| !f.child).map(|f| (f.hwnd(), f.mouse.get())) else { return };
    let (hwnd, (x, _)) = full;
    // SAFETY: plain queries and a cursor that outlives the call.
    unsafe {
        let mut at = POINT::default();
        if GetCursorPos(&mut at).is_ok() && WindowFromPoint(at) == hwnd && x >= 0 {
            SetCursor(wanted_vrr_cursor(e));
        }
    }
}

fn wanted_vrr_cursor(e: &Engine) -> Option<HCURSOR> {
    let full = e.full.borrow();
    let full = full.as_ref()?;
    let app = e.app.try_borrow().ok()?;
    if app.captured {
        return None;
    }
    if !e.got_shape.get() {
        return Some(full.arrow);
    }
    if app.session.as_ref().is_some_and(|s| s.shared.cursor_gone.load(Ordering::Relaxed)) {
        return None;
    }
    e.cursor.get()
}

fn point(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// Whether `host` currently has an active session whose non-overlay input goes to the remote
/// computer (either windowed/borderless-fullscreen over the underlay, or GPUI overlay over VRR).
fn host_session_active(e: &Engine) -> bool {
    e.app.try_borrow().is_ok_and(|a| a.screen == Screen::Session && a.session.is_some())
}

/// Subclass on GPUI's `host` window:
/// - keeps the video underlay aligned directly behind `host`;
/// - forwards non-overlay mouse, wheel, cursor, and raw-scancode keyboard events to the remote
///   computer while leaving the GPUI pill, menus, dialogs, caption buttons, and resize borders
///   entirely to GPUI.
unsafe extern "system" fn hosting(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
    let e = engine();
    let active = e.as_ref().is_some_and(|e| host_session_active(e));
    if let Some(e) = &e {
        // SAFETY: Win32 input handling on our own window on the UI thread.
        unsafe {
            match msg {
                WM_MOUSEMOVE if active => {
                    // Always pass to GPUI first so top-edge hover reveal & pill buttons stay responsive.
                    let res = DefSubclassProc(hwnd, msg, w, l);
                    let (x, y) = point(l);
                    if !e.captured.get() && (e.buttons.get() != 0 || (!e.overlay_takes(x, y) && e.forwarding())) {
                        e.pointer(x, y);
                    }
                    return res;
                }
                WM_NCMOUSEMOVE if active => {
                    // Top resize edge sends WM_NCMOUSEMOVE instead of WM_MOUSEMOVE: still wake the hover pill.
                    let res = DefSubclassProc(hwnd, msg, w, l);
                    let mut at = POINT { x: (l.0 & 0xFFFF) as i16 as i32, y: ((l.0 >> 16) & 0xFFFF) as i16 as i32 };
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut at);
                    let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                    if !e.captured.get() && at.y >= 0 && at.y < (6.0 * scale) as i32 {
                        e.bar_edge_seq.set(e.bar_edge_seq.get().wrapping_add(1));
                        e.notify_app();
                    }
                    return res;
                }
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP if active => {
                    let (which, down, handled_ret) = match msg {
                        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => (0, true, LRESULT(0)),
                        WM_LBUTTONUP => (0, false, LRESULT(0)),
                        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => (1, true, LRESULT(0)),
                        WM_RBUTTONUP => (1, false, LRESULT(0)),
                        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => (2, true, LRESULT(0)),
                        WM_MBUTTONUP => (2, false, LRESULT(0)),
                        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
                            let xb = ((w.0 >> 16) & 0xFFFF) as u16;
                            let which = if xb == 1 { 3 } else if xb == 2 { 4 } else { -1 };
                            (which, msg != WM_XBUTTONUP, LRESULT(1))
                        }
                        _ => (-1, false, LRESULT(0)),
                    };
                    if which >= 0 {
                        let (x, y) = point(l);
                        let bit = 1u8 << which;
                        if e.captured.get() {
                            e.button(which, down, None);
                            return handled_ret;
                        }
                        if down {
                            if e.buttons.get() != 0 || (!e.overlay_takes(x, y) && e.forwarding()) {
                                let _ = SetFocus(Some(hwnd));
                                e.button(which, true, Some((x, y)));
                                SetCapture(hwnd);
                                return handled_ret;
                            }
                        } else if e.buttons.get() & bit != 0 {
                            e.button(which, false, Some((x, y)));
                            if e.buttons.get() == 0 {
                                let _ = ReleaseCapture();
                            }
                            return handled_ret;
                        }
                    }
                }
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL if active => {
                    let mut at = POINT { x: (l.0 & 0xFFFF) as i16 as i32, y: ((l.0 >> 16) & 0xFFFF) as i16 as i32 };
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut at);
                    if e.captured.get() || (e.forwarding() && !e.overlay_takes(at.x, at.y)) {
                        e.wheel(((w.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0, msg == WM_MOUSEHWHEEL);
                        return LRESULT(0);
                    }
                }
                WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP if active => {
                    let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                    let vk = w.0 as u32;
                    let mut scancode = ((l.0 >> 16) & 0xFF) as u16;
                    if scancode == 0 {
                        scancode = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) as u16;
                    }
                    let extended = l.0 & (1 << 24) != 0;
                    let repeat = down && l.0 & (1 << 30) != 0;
                    if e.picture_key(scancode, extended, down, repeat) {
                        return LRESULT(0);
                    }
                }
                WM_CHAR | WM_SYSCHAR if active && e.forwarding() => {
                    return LRESULT(0);
                }
                WM_SETCURSOR if active && (l.0 & 0xFFFF) as u32 == HTCLIENT => {
                    if let Some(cursor) = e.windowed_cursor() {
                        SetCursor(cursor);
                        return LRESULT(1);
                    }
                }
                WM_KILLFOCUS if active => {
                    e.hold_pointer(false);
                    e.release_keys();
                }
                _ => {}
            }
        }
    }
    // SAFETY: the next procedure in the chain (GPUI).
    let result = unsafe { DefSubclassProc(hwnd, msg, w, l) };
    if let Some(e) = e {
        match msg {
            WM_WINDOWPOSCHANGED | WM_MOVE | WM_SIZE | WM_SHOWWINDOW | WM_ACTIVATE => {
                if let Some(pane) = e.full.try_borrow().ok().and_then(|f| f.clone()).filter(|f| f.child) {
                    sync_pane(&e, &pane);
                }
                sync_vrr_overlay(&e);
            }
            WM_DESTROY => {
                leave(&e, false);
            }
            _ => {}
        }
    }
    result
}

/// Window procedure for the engine's video windows (no-op for the click-through underlay; full
/// raw input forwarding + top-edge wake for the dedicated VRR full-screen window).
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: passing the message on as it came.
    let pass = || unsafe { DefWindowProcW(hwnd, msg, w, l) };
    let Some(e) = engine() else { return pass() };
    let Some(full) = e.full.try_borrow().ok().and_then(|f| f.clone()).filter(|f| f.hwnd == hwnd.0 as isize) else { return pass() };
    if full.child {
        // Underlay window: click-through, never focused, pure DirectComposition video.
        return match msg {
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                // SAFETY: validate paint rect on our own window.
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(hwnd), None);
                }
                e.app.borrow().scene.poke();
                LRESULT(0)
            }
            _ => pass(),
        };
    }
    // Dedicated VRR full-screen window (`!full.child`).
    // SAFETY: Win32 calls on our own window.
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                let (x, y) = point(l);
                full.mouse.set((x, y));
                if !e.captured.get() {
                    if y < (4.0 * full.scale()) as i32 {
                        e.bar_edge_seq.set(e.bar_edge_seq.get().wrapping_add(1));
                        e.overlay_visible.set(true);
                        sync_vrr_overlay(&e);
                        e.notify_app();
                    }
                    if e.buttons.get() != 0 || e.forwarding() {
                        e.pointer(x, y);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
                let (which, down, ret) = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => (0, true, LRESULT(0)),
                    WM_LBUTTONUP => (0, false, LRESULT(0)),
                    WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => (1, true, LRESULT(0)),
                    WM_RBUTTONUP => (1, false, LRESULT(0)),
                    WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => (2, true, LRESULT(0)),
                    WM_MBUTTONUP => (2, false, LRESULT(0)),
                    WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
                        let xb = ((w.0 >> 16) & 0xFFFF) as u16;
                        let which = if xb == 1 { 3 } else if xb == 2 { 4 } else { -1 };
                        (which, msg != WM_XBUTTONUP, LRESULT(1))
                    }
                    _ => (-1, false, LRESULT(0)),
                };
                if which >= 0 {
                    let (x, y) = point(l);
                    if e.captured.get() {
                        e.button(which, down, None);
                    } else if down {
                        let _ = SetFocus(Some(hwnd));
                        e.button(which, true, Some((x, y)));
                        SetCapture(hwnd);
                    } else {
                        e.button(which, false, Some((x, y)));
                        if e.buttons.get() == 0 {
                            let _ = ReleaseCapture();
                        }
                    }
                }
                ret
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                if e.forwarding() {
                    e.wheel(((w.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0, msg == WM_MOUSEHWHEEL);
                }
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let vk = w.0 as u32;
                let mut scancode = ((l.0 >> 16) & 0xFF) as u16;
                if scancode == 0 {
                    scancode = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) as u16;
                }
                let extended = l.0 & (1 << 24) != 0;
                let repeat = down && l.0 & (1 << 30) != 0;
                if e.picture_key(scancode, extended, down, repeat) {
                    LRESULT(0)
                } else if matches!(msg, WM_SYSKEYDOWN | WM_SYSKEYUP) {
                    pass()
                } else {
                    LRESULT(0)
                }
            }
            WM_SYSCHAR => {
                if e.forwarding() { LRESULT(0) } else { pass() }
            }
            WM_KILLFOCUS => {
                // Keep keys/capture released if focus moved outside our session windows.
                if GetForegroundWindow().0 as isize != e.host.get() {
                    e.hold_pointer(false);
                    e.release_keys();
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                sync_vrr_overlay(&e);
                LRESULT(0)
            }
            WM_SIZE => {
                sized(&e, &full, (l.0 & 0xFFFF) as u32, ((l.0 >> 16) & 0xFFFF) as u32);
                LRESULT(0)
            }
            WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT => {
                SetCursor(wanted_vrr_cursor(&e));
                LRESULT(1)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(hwnd), None);
                e.app.borrow().scene.poke();
                LRESULT(0)
            }
            WM_CLOSE => {
                e.app.borrow_mut().update(Msg::ToggleFullscreen);
                e.publish();
                LRESULT(0)
            }
            _ => pass(),
        }
    }
}
