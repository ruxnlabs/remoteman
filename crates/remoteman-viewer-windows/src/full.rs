//! Full screen: the session's picture in a top-level window of the engine's own over the whole
//! monitor, with the old program's bar (drawn with Direct2D, `session.rs`) coming out at the top
//! edge, the keyboard and the pointer. The app's window waits hidden behind it.
//!
//! Why not the app's own window in full screen: a picture composed by the desktop inside
//! another window never makes a monitor vary its refresh. What does is an
//! activated top-level window presenting into an HWND flip swap chain with tearing allowed
//! (measured on an RTX 5090 with an ASUS XG32UCWMG at 240 Hz: `probe.rs`, and this window
//! with `--watch-vblank`). With the "Variable refresh rate" switch on, the draw thread presents
//! into such a swap chain here (`draw::Surface::Full`), on a Direct3D device that does nothing
//! else (on the engine's, which decodes, the desktop composed it at the monitor's fixed rate);
//! the bar is a DirectComposition layer over it, hung there only while something of the app's
//! is shown. With it off, the picture is a layer for the compositor under the bar's, and the
//! monitor keeps its own refresh (`varies`).
//!
//! Input here is the old window's: what isn't the bar's or its menus' goes to the computer.
//!
//! In the app's window a session is shown the same way, in a window of the engine's own: a child
//! of the app's window over its whole client area (the pane, `pane`), presenting through the
//! compositor with the kit's bar docked at its top (or floating, "Show the bar on hover") and
//! its own window buttons. It is shown while the state is a session and hidden otherwise, when
//! the app's own pages are what the window shows. Its bar's empty part moves the app's window,
//! and its top edge sizes it. Full screen takes the picture from it and gives it back.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, MAPVK_VK_TO_VSC, MapVirtualKeyW, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::app::{Hit, Msg, Pointer, Screen};
use crate::engine::{Engine, engine};
use crate::stream::{pack, pack_scale};

pub(crate) struct Full {
    pub(crate) hwnd: isize,
    /// The pane in the app's window, not full screen.
    pub(crate) child: bool,
    /// The pane is shown (a session is on).
    shown: Cell<bool>,
    /// The monitor it covers (left, top, width, height), in pixels.
    pub(crate) rect: (i32, i32, i32, i32),
    /// Where the pointer last was, in pixels; whether Windows says when it leaves.
    mouse: Cell<(i32, i32)>,
    tracking: Cell<bool>,
    arrow: HCURSOR,
    /// The picture is presented so that the monitor follows the frames (`varies`).
    varies: Cell<bool>,
}

/// Whether full screen presents so that a monitor that varies its refresh follows the frames:
/// the "Variable refresh rate" switch, on such a monitor, where DXGI allows tearing. Then the
/// picture is in the window's own swap chain (`draw::Surface::Full`); otherwise it is in a swap
/// chain for composition under the bar's layer, as in the old window (`draw::Surface::Window`),
/// which keeps the monitor at its own refresh. (Measured on this PC's 240 Hz monitor: the
/// window's own swap chain makes the driver's G-SYNC/FreeSync follow the frames, about 107 a
/// second from a Mac at 4K, whether or not each is presented with tearing allowed; a swap chain
/// for composition left it at 240 Hz.)
pub(crate) fn varies(e: &Engine) -> bool {
    let Ok(app) = e.app.try_borrow() else { return false };
    let range = *app.scene.vrr_range.lock().unwrap();
    let on = crate::features::FEATURES.variable_refresh && app.store.settings.variable_refresh;
    crate::monitor::variable_refresh(on, true, range, app.scene.tearing_allowed.load(Ordering::Relaxed)).0
}

/// The draw thread for the full-screen window `hwnd`, presenting as `varies` says.
fn draw_into(e: &Engine, hwnd: isize, varies: bool) -> Result<std::thread::JoinHandle<()>> {
    let (gpu, scene, shot) = {
        let app = e.app.borrow();
        (app.gpu.clone(), app.scene.clone(), app.args.shot.clone())
    };
    struct SendHwnd(isize);
    let handle = SendHwnd(hwnd);
    let child = e.full.borrow().as_ref().is_some_and(|f| f.child && f.hwnd == hwnd);
    if child {
        say!("window: the session's pane presents through the desktop's compositor");
    } else {
        say!("full screen: {}", if varies { "presenting in the window's own swap chain: a monitor that varies its refresh follows the frames" } else { "presenting through the desktop's compositor: the monitor keeps its own refresh" });
    }
    crate::draw::start_on(gpu, scene, move || {
        let handle = handle;
        let hwnd = HWND(handle.0 as *mut _);
        if varies { crate::draw::Surface::Full(hwnd) } else { crate::draw::Surface::Window(hwnd) }
    }, shot)
}

/// In full screen, when the switch (or the monitor) changes how the picture should be
/// presented: the draw thread starts again the other way.
pub(crate) fn follow_refresh(e: &Engine) {
    let Some(full) = e.full.borrow().clone() else { return };
    if full.child {
        return;
    }
    let now = varies(e);
    if full.varies.get() == now {
        return;
    }
    let scene = e.app.borrow().scene.clone();
    e.stop_drawing(&scene);
    full.varies.set(now);
    match draw_into(e, full.hwnd, now) {
        Ok(drawing) => *e.drawing.borrow_mut() = Some(drawing),
        Err(err) => say!("full screen: can't present the picture again: {err:#}"),
    }
}

impl Full {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    /// The top-level window: the app's for the pane, its own in full screen.
    fn root(&self) -> HWND {
        // SAFETY: a plain query on our own window.
        unsafe { GetAncestor(self.hwnd(), GA_ROOT) }
    }

    fn scale(&self) -> f32 {
        // SAFETY: a query on our own window.
        unsafe { GetDpiForWindow(self.hwnd()).max(96) as f32 / 96.0 }
    }
}

/// How far down from the pane's top edge (in the app's units) the app's window has the pointer,
/// to size itself from there.
const EDGE: f32 = 5.0;

/// The class both windows are of.
fn class() -> Result<windows::Win32::Foundation::HINSTANCE> {
    // SAFETY: a class whose name and procedure live as long as the process; registering it again
    // fails harmlessly.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            lpszClassName: w!("remoteman-engine-full"),
            // The exe's own icon (its first), for the taskbar and Alt+Tab.
            hIcon: LoadIconW(Some(instance.into()), windows::core::PCWSTR(1 as _)).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&class);
        Ok(instance.into())
    }
}

/// The client area's new size, told to the app and the draw thread; in the pane, also the
/// monitor under the app's window and whether that is maximised.
fn sized(e: &Engine, full: &Full, cw: u32, ch: u32) {
    if cw == 0 || ch == 0 {
        return;
    }
    let scale = full.scale();
    // SAFETY: a plain query.
    let maximised = full.child && unsafe { IsZoomed(full.root()).as_bool() };
    if full.child {
        e.panel.set((0, 0, cw as i32, ch as i32));
        e.panel_scale.set((scale, scale));
        let (mw, mh, hz, ..) = crate::window::monitor_of(full.root());
        if let Ok(mut app) = e.app.try_borrow_mut() {
            app.monitor = (mw, mh, hz);
        }
    }
    event(e, |app| {
        app.scene.client_size.store(pack(cw, ch), Ordering::Relaxed);
        app.scene.panel_scale.store(pack_scale(1.0, 1.0), Ordering::Relaxed);
        app.resized(cw as f32 / scale, ch as f32 / scale, scale, maximised);
        app.scene.poke();
    });
}

/// The pane: a child of the app's window over its client area, hidden until a session is on.
/// The picture and the kit are drawn into it from now on (but in full screen).
pub(crate) fn pane(e: &Engine) -> Result<()> {
    if e.full.borrow().is_some() {
        return Ok(());
    }
    let host = HWND(e.host.get() as *mut _);
    let mut client = RECT::default();
    // SAFETY: Win32 calls with structures that live through each call; the windows are ours.
    let hwnd = unsafe {
        GetClientRect(host, &mut client)?;
        let instance = class()?;
        CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("remoteman-engine-full"), w!("remoteman: the session"), WS_CHILD | WS_CLIPSIBLINGS, 0, 0, client.right.max(1), client.bottom.max(1), Some(host), None, Some(instance), None).context("the session's pane")?
    };
    // SAFETY: a plain load.
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let full = Rc::new(Full { hwnd: hwnd.0 as isize, child: true, shown: Cell::new(false), rect: (0, 0, client.right, client.bottom), mouse: Cell::new((-1, -1)), tracking: Cell::new(false), arrow, varies: Cell::new(false) });
    *e.full.borrow_mut() = Some(full.clone());
    e.app.borrow_mut().panel = false;
    sized(e, &full, client.right.max(1) as u32, client.bottom.max(1) as u32);
    match draw_into(e, hwnd.0 as isize, false) {
        Ok(drawing) => *e.drawing.borrow_mut() = Some(drawing),
        Err(err) => {
            leave(e, false);
            return Err(err);
        }
    }
    // SAFETY: the app's window, on this thread: its size is the pane's, and its keyboard the
    // pane's while a session is shown.
    unsafe {
        let _ = SetWindowSubclass(host, Some(hosting), 0x524d50, 0);
    }
    show(e);
    Ok(())
}

/// The pane is shown while the state is a session, and hidden otherwise.
pub(crate) fn show(e: &Engine) {
    let Some(pane) = e.full.try_borrow().ok().and_then(|f| f.clone()).filter(|f| f.child) else { return };
    let on = e.app.try_borrow().is_ok_and(|a| a.screen == Screen::Session && a.session.is_some());
    if pane.shown.replace(on) == on {
        return;
    }
    // SAFETY: our own window, on this thread.
    unsafe {
        let _ = SetWindowPos(pane.hwnd(), Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
        if on && GetForegroundWindow() == pane.root() {
            let _ = SetFocus(Some(pane.hwnd()));
        } else if !on && GetFocus() == pane.hwnd() {
            let _ = SetFocus(Some(pane.root()));
        }
    }
    say!("window: the session's pane {}", if on { "is shown" } else { "is hidden: the app's page is seen" });
}

/// The app's window, subclassed: the pane follows its size and takes its keyboard.
unsafe extern "system" fn hosting(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
    // SAFETY: the next procedure in the chain, first.
    let result = unsafe { DefSubclassProc(hwnd, msg, w, l) };
    let pane = engine().and_then(|e| e.full.try_borrow().ok().and_then(|f| f.clone())).filter(|f| f.child);
    if let Some(pane) = pane {
        // SAFETY: our own child window, on this thread.
        unsafe {
            match msg {
                WM_SIZE if w.0 as u32 != SIZE_MINIMIZED => {
                    let (cw, ch) = ((l.0 & 0xFFFF) as i32, ((l.0 >> 16) & 0xFFFF) as i32);
                    let _ = SetWindowPos(pane.hwnd(), None, 0, 0, cw.max(1), ch.max(1), SWP_NOZORDER | SWP_NOACTIVATE);
                }
                WM_SETFOCUS if pane.shown.get() => {
                    let _ = SetFocus(Some(pane.hwnd()));
                }
                // The pane gives its top edge to this window (which sizes itself there, see the
                // pane's WM_NCHITTEST), so the pane never hears the pointer reach the edge: this
                // window tells the bar, which comes out (otherwise only a move that skipped the
                // band brought it out, rarely).
                WM_MOUSEMOVE | WM_NCMOUSEMOVE if pane.shown.get() => {
                    let mut at = POINT { x: (l.0 & 0xFFFF) as i16 as i32, y: ((l.0 >> 16) & 0xFFFF) as i16 as i32 };
                    if msg == WM_NCMOUSEMOVE {
                        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(pane.hwnd(), &mut at);
                    }
                    if let Some(e) = engine() {
                        if at.y < (EDGE * pane.scale()) as i32 && !e.app.try_borrow().is_ok_and(|a| a.captured) {
                            let x = at.x as f32 / pane.scale();
                            event(&e, |app| app.mouse_move(x, 0.0));
                        }
                    }
                }
                // Gone from the edge, and not into the pane (which says when it is left itself).
                WM_MOUSELEAVE | WM_NCMOUSELEAVE if pane.shown.get() && pane.mouse.get() == (-1, -1) => {
                    if let Some(e) = engine() {
                        event(&e, |app| app.mouse_leave());
                    }
                }
                _ => {}
            }
        }
    }
    result
}

/// Go full screen on the monitor the app's window is on.
pub(crate) fn enter(e: &Engine) -> Result<()> {
    if e.full.borrow().as_ref().is_some_and(|f| !f.child) {
        return Ok(());
    }
    let host = HWND(e.host.get() as *mut _);
    let (.., r, _) = crate::window::monitor_of(host);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let (scene, title) = {
        let app = e.app.borrow();
        (app.scene.clone(), app.session.as_ref().map(|s| format!("{} - remoteman", s.target.name)).unwrap_or_else(|| "remoteman".into()))
    };
    // Whatever the computer was told is down is let go before the keyboard moves, and the one
    // draw thread that presents the session's pictures moves from the pane to this window.
    e.release_keys();
    e.hold_pointer(false);
    e.stop_drawing(&scene);
    if let Some(pane) = e.full.borrow_mut().take() {
        // SAFETY: our own window.
        unsafe {
            let _ = DestroyWindow(pane.hwnd());
        }
    }
    // SAFETY: Win32 calls with structures that live through each call; the window is ours.
    let hwnd = unsafe {
        let instance = class()?;
        CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("remoteman-engine-full"), &windows::core::HSTRING::from(title), WS_POPUP, r.left, r.top, w, h, None, None, Some(instance), None).context("the full-screen window")?
    };
    // SAFETY: a plain load.
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let presenting = varies(e);
    *e.full.borrow_mut() = Some(Rc::new(Full { hwnd: hwnd.0 as isize, child: false, shown: Cell::new(true), rect: (r.left, r.top, w, h), mouse: Cell::new((-1, -1)), tracking: Cell::new(false), arrow, varies: Cell::new(presenting) }));
    let scale = e.full.borrow().as_ref().map_or(1.0, |f| f.scale());
    {
        let mut app = e.app.borrow_mut();
        app.panel = false;
        app.set_fullscreen(true);
        app.scene.client_size.store(pack(w as u32, h as u32), Ordering::Relaxed);
        app.scene.panel_scale.store(pack_scale(1.0, 1.0), Ordering::Relaxed);
        app.resized(w as f32 / scale, h as f32 / scale, scale, false);
    }
    match draw_into(e, hwnd.0 as isize, presenting) {
        Ok(drawing) => *e.drawing.borrow_mut() = Some(drawing),
        Err(err) => {
            leave(e, true);
            return Err(err);
        }
    }
    // SAFETY: calls on our windows; this process has the foreground (the person just asked).
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = ShowWindow(host, SW_HIDE);
    }
    say!("full screen: a window of its own, {w}x{h} at {:.0} % scaling; the app's window waits behind it", scale * 100.0);
    Ok(())
}

/// Back from full screen: the picture goes back to the pane in the app's window (`back`), which
/// comes out again. Without `back` (the app is closing) only the window goes, the pane too.
pub(crate) fn leave(e: &Engine, back: bool) {
    if back && e.full.borrow().as_ref().is_some_and(|f| f.child) {
        return;
    }
    let Some(full) = e.full.borrow_mut().take() else { return };
    e.release_keys();
    e.hold_pointer(false);
    let scene = e.app.borrow().scene.clone();
    e.stop_drawing(&scene);
    // SAFETY: our own window.
    unsafe {
        let _ = DestroyWindow(full.hwnd());
    }
    if full.child {
        return;
    }
    e.app.borrow_mut().set_fullscreen(false);
    if back {
        let host = HWND(e.host.get() as *mut _);
        // SAFETY: the app's window, which this process may bring to the front.
        unsafe {
            let _ = ShowWindow(host, SW_SHOW);
            let _ = SetForegroundWindow(host);
        }
        if let Err(err) = pane(e) {
            say!("full screen: the app's window can't show pictures again: {err:#}");
        }
    }
    say!("full screen: left; the picture is in the app's window again");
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

/// The cursor as it should be now, if the pointer is over the window.
pub(crate) fn set_cursor(e: &Engine) {
    let Some(full) = e.full.borrow().as_ref().map(|f| (f.hwnd(), f.mouse.get())) else { return };
    let (hwnd, (x, _)) = full;
    // SAFETY: plain queries and a cursor that outlives the call.
    unsafe {
        let mut at = POINT::default();
        if GetCursorPos(&mut at).is_ok() && WindowFromPoint(at) == hwnd && x >= 0 {
            SetCursor(wanted_cursor(e));
        }
    }
}

fn wanted_cursor(e: &Engine) -> Option<HCURSOR> {
    let full = e.full.borrow();
    let full = full.as_ref()?;
    let (x, y) = full.mouse.get();
    let scale = full.scale();
    let app = e.app.try_borrow().ok()?;
    if app.captured {
        // The computer's own is drawn over the picture instead.
        return None;
    }
    let gone = app.session.as_ref().is_some_and(|s| s.shared.cursor_gone.load(Ordering::Relaxed));
    match app.pointer(x as f32 / scale, y as f32 / scale) {
        // Until the host has sent a shape, the ordinary arrow.
        Pointer::Theirs if !e.got_shape.get() => Some(full.arrow),
        Pointer::Theirs if gone => None,
        Pointer::Theirs => e.cursor.get(),
        _ => Some(full.arrow),
    }
}

fn point(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// Hand something to the app (the kit's bar and menus), then do what comes back.
fn event<R>(e: &Engine, f: impl FnOnce(&mut crate::app::App) -> R) -> Option<R> {
    let result = {
        let mut app = e.app.try_borrow_mut().ok()?;
        f(&mut app)
    };
    e.publish();
    Some(result)
}

fn moved(e: &Engine, full: &Full, x: i32, y: i32) {
    full.mouse.set((x, y));
    if !full.tracking.replace(true) {
        let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: full.hwnd(), dwHoverTime: 0 };
        // SAFETY: the structure lives through the call.
        unsafe {
            let _ = TrackMouseEvent(&mut track);
        }
    }
    if e.app.borrow().captured {
        // Its movement comes as raw input (the engine's own window hears it).
        return;
    }
    let scale = full.scale();
    // The state is looked at again only if the move changed something of the bar's: a mouse
    // that reports 8000 times a second would otherwise have this thread rebuild it thousands of
    // times a second (measured: a quarter of its time).
    let (taken, changed) = match e.app.try_borrow_mut() {
        Ok(mut app) => {
            let taken = app.mouse_move(x as f32 / scale, y as f32 / scale);
            (taken, app.dirty || !app.effects.is_empty())
        }
        Err(_) => (true, false),
    };
    if changed {
        e.publish();
    }
    // A button held on the picture keeps the pointer the computer's, wherever it goes.
    if e.buttons.get() != 0 || (!taken && e.forwarding()) {
        e.pointer(x, y);
    }
}

fn button(e: &Engine, full: &Full, which: i32, down: bool, l: LPARAM) {
    let (x, y) = point(l);
    let scale = full.scale();
    let (dx, dy) = (x as f32 / scale, y as f32 / scale);
    let bit = 1u8 << which;
    // SAFETY: focus and capture for our own window.
    unsafe {
        if e.app.borrow().captured {
            e.button(which, down, None);
            return;
        }
        if down {
            let _ = SetFocus(Some(full.hwnd()));
            let taken = if e.buttons.get() != 0 {
                false
            } else if which == 0 {
                event(e, |app| app.mouse_down(dx, dy)).unwrap_or(true)
            } else {
                e.app.try_borrow().map(|app| app.over_interface(dx, dy)).unwrap_or(true)
            };
            if !taken && e.forwarding() {
                e.button(which, true, Some((x, y)));
            }
            SetCapture(full.hwnd());
        } else {
            if e.buttons.get() & bit != 0 {
                e.button(which, false, Some((x, y)));
            } else if which == 0 {
                event(e, |app| app.mouse_up(dx, dy));
            }
            if e.buttons.get() == 0 {
                let _ = ReleaseCapture();
            }
        }
    }
}

fn wheel(e: &Engine, full: &Full, notches: f32, horizontal: bool) {
    let (x, y) = full.mouse.get();
    let scale = full.scale();
    let theirs = e.app.try_borrow().map(|app| app.forwarding() && !app.over_interface(x as f32 / scale, y as f32 / scale)).unwrap_or(false);
    if theirs {
        e.wheel(notches, horizontal);
    } else if !horizontal {
        event(e, |app| app.wheel(notches));
    }
}

/// A press on the pane's bar where nothing of it is: the window's caption.
fn caption(e: &Engine, full: &Full, l: LPARAM) -> bool {
    let (x, y) = point(l);
    let scale = full.scale();
    e.app.try_borrow().is_ok_and(|app| !app.captured && app.menu.is_none() && app.hit(x as f32 / scale, y as f32 / scale) == Hit::Caption)
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: passing the message on as it came.
    let pass = || unsafe { DefWindowProcW(hwnd, msg, w, l) };
    let Some(e) = engine() else { return pass() };
    // (Held apart from the engine's cell, so that nothing stays borrowed while the app works.)
    let Some(full) = e.full.try_borrow().ok().and_then(|f| f.clone()).filter(|f| f.hwnd == hwnd.0 as isize) else { return pass() };
    // SAFETY: Win32 calls on our own window, with what Windows hands over with the message.
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                let (x, y) = point(l);
                moved(&e, &full, x, y);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                full.tracking.set(false);
                full.mouse.set((-1, -1));
                event(&e, |app| app.mouse_leave());
                LRESULT(0)
            }
            // The pane's bar moves the app's window, and twice maximises it, as a title bar does.
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if full.child && caption(&e, &full, l) => {
                let root = full.root();
                if msg == WM_LBUTTONDBLCLK {
                    let _ = ShowWindow(root, if IsZoomed(root).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                } else {
                    let _ = ReleaseCapture();
                    SendMessageW(root, WM_SYSCOMMAND, Some(WPARAM((SC_MOVE | 2) as usize)), Some(LPARAM(0)));
                }
                LRESULT(0)
            }
            // The pane's top edge sizes the app's window (which answers for it).
            WM_NCHITTEST if full.child => {
                let mut at = POINT { x: (l.0 & 0xFFFF) as i16 as i32, y: ((l.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut at);
                if !IsZoomed(full.root()).as_bool() && at.y < (EDGE * full.scale()) as i32 {
                    LRESULT(HTTRANSPARENT as isize)
                } else {
                    LRESULT(HTCLIENT as isize)
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                button(&e, &full, 0, true, l);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                button(&e, &full, 0, false, l);
                LRESULT(0)
            }
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
                button(&e, &full, 1, true, l);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                button(&e, &full, 1, false, l);
                LRESULT(0)
            }
            WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
                button(&e, &full, 2, true, l);
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                button(&e, &full, 2, false, l);
                LRESULT(0)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                wheel(&e, &full, ((w.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0, msg == WM_MOUSEHWHEEL);
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let vk = w.0 as u32;
                let mut scancode = ((l.0 >> 16) & 0xFF) as u16;
                if scancode == 0 {
                    // Keys made up by software may only name the key's meaning.
                    scancode = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) as u16;
                }
                let extended = l.0 & (1 << 24) != 0;
                let repeat = down && l.0 & (1 << 30) != 0;
                // F11, Ctrl+Alt+Shift+I and the computer's keys, as on the panel.
                if e.picture_key(scancode, extended, down, repeat) {
                    LRESULT(0)
                } else if down {
                    let held = |vk: i32| GetKeyState(vk) < 0;
                    // The kit's menus and the bar take keys while one is open.
                    let used = event(&e, |app| app.key_down(vk, held(0x10), held(0x11))).unwrap_or(false);
                    if msg == WM_SYSKEYDOWN && !used { pass() } else { LRESULT(0) }
                } else if msg == WM_SYSKEYUP {
                    pass()
                } else {
                    LRESULT(0)
                }
            }
            WM_CHAR => {
                if !e.forwarding() {
                    event(&e, |app| app.char(w.0 as u16));
                }
                LRESULT(0)
            }
            // Not handing these on keeps Alt from opening the window's menu during a session.
            WM_SYSCHAR => {
                if e.forwarding() { LRESULT(0) } else { pass() }
            }
            WM_KILLFOCUS => {
                e.hold_pointer(false);
                e.release_keys();
                event(&e, |app| app.blur());
                LRESULT(0)
            }
            WM_SIZE => {
                sized(&e, &full, (l.0 & 0xFFFF) as u32, ((l.0 >> 16) & 0xFFFF) as u32);
                LRESULT(0)
            }
            WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT => {
                SetCursor(wanted_cursor(&e));
                LRESULT(1)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(hwnd), None);
                e.app.borrow().scene.poke();
                LRESULT(0)
            }
            // Alt+F4 while a menu of the bar is open (otherwise it goes to the computer): out of
            // full screen, not out of the app.
            WM_CLOSE if !full.child => {
                event(&e, |app| app.update(Msg::ToggleFullscreen));
                LRESULT(0)
            }
            _ => pass(),
        }
    }
}
