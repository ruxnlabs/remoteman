#[path = "desktop_window.rs"]
mod desktop_window;
#[path = "paint.rs"]
mod paint;

use crate::guard;
use crate::measurement::{Capture, Counts, Sample, State};
use anyhow::{Context, Result, ensure};
use std::cell::Cell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WAIT_FAILED, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::{
    GetCurrentInputMessageSource, IMDT_KEYBOARD, IMDT_MOUSE, IMO_HARDWARE, IMO_INJECTED,
    INPUT_MESSAGE_SOURCE,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, PCWSTR, w};

#[derive(Clone, Copy, Default)]
enum Dispatch {
    #[default]
    Idle,
    Pending(HWND, u32),
    Space,
    Observed(Sample),
}

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State::Prompt) };
    static DISPATCH: Cell<Dispatch> = const { Cell::new(Dispatch::Idle) };
    static PANEL: Cell<(Counts, u32)> = Cell::default();
    static LAST_QUERY: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn stop(reason: &'static str) {
    STATE.set(STATE.get().stop(reason));
}

// The host checks a claimed window at least every 100 ms, even while idle.
// End observation after a disconnect. A late check cannot reopen the run.
fn check_host() {
    if LAST_QUERY
        .get()
        .is_some_and(|last| last.elapsed() >= Duration::from_secs(2))
    {
        stop("host_lost");
    }
}

fn neutral_for_claim() -> bool {
    // Both the window queue and current physical state must be neutral.
    // A sent CLAIM can run before a newly queued press is dispatched.
    const CONTROLS: &[VIRTUAL_KEY] = &[
        VK_SPACE,
        VK_SHIFT,
        VK_CONTROL,
        VK_MENU,
        VK_LWIN,
        VK_RWIN,
        VK_LBUTTON,
        VK_RBUTTON,
        VK_MBUTTON,
        VK_XBUTTON1,
        VK_XBUTTON2,
    ];
    // SAFETY: this foreground window is on its own active input desktop.
    // Read only the down bit. Nothing is retained or logged.
    CONTROLS
        .iter()
        .all(|k| unsafe { GetKeyState(k.0 as i32) >= 0 && GetAsyncKeyState(k.0 as i32) >= 0 })
}

fn query(window: HWND, claim: bool) -> LRESULT {
    if STATE.get().deadline().is_none() {
        return LRESULT(0);
    }
    // SAFETY: check the receiver's own input desktop and queue independently
    // of the host. A posted message cannot claim the one-shot authorization.
    unsafe {
        if InSendMessageEx(None) != ISMEX_SEND {
            return LRESULT(0);
        }
        if GetFocus() != window
            || GetForegroundWindow() != window
            || !GetCapture().is_invalid()
            || !guard::input_desktop()
        {
            stop("focus");
            return LRESULT(0);
        }
    }
    check_host();
    if claim && matches!(STATE.get(), State::Ready(_)) && !neutral_for_claim() {
        stop("invalid_start");
        return LRESULT(0);
    }
    let mut state = STATE.get();
    let deadline = state.query(claim, guard::tick().unwrap_or(i64::MAX));
    STATE.set(state);
    if deadline != 0 {
        LAST_QUERY.set(Some(Instant::now()));
    }
    LRESULT(deadline as isize)
}

fn input(window: HWND, message: u32, w: WPARAM, l: LPARAM) {
    let dispatch = guard::tick();
    let key = matches!(message, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP);
    let down = matches!(
        message,
        WM_KEYDOWN
            | WM_SYSKEYDOWN
            | WM_LBUTTONDOWN
            | WM_MBUTTONDOWN
            | WM_RBUTTONDOWN
            | WM_XBUTTONDOWN
    );
    if key && w.0 == VK_ESCAPE.0 as usize {
        stop("esc");
        return;
    }
    let active = matches!(STATE.get(), State::Active(_));
    if !active && !(key && w.0 == VK_SPACE.0 as usize && STATE.get().deadline().is_none()) {
        if matches!(STATE.get(), State::Pressed | State::Ready(_)) {
            stop("invalid_start");
        }
        return;
    }
    let mut source = INPUT_MESSAGE_SOURCE::default();
    // SAFETY: only the first matching callback for our own dequeued message
    // can report an observation. Never retain a key, scan code or text.
    unsafe {
        if !matches!(DISPATCH.take(), Dispatch::Pending(h, m) if h == window && m == message)
            || InSendMessageEx(None) != ISMEX_NOSEND
            || GetCurrentInputMessageSource(&mut source).is_err()
            || source.deviceType != if key { IMDT_KEYBOARD } else { IMDT_MOUSE }
            || !matches!(source.originId, IMO_HARDWARE | IMO_INJECTED)
        {
            stop("source");
            return;
        }
        if !active {
            let pressed = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
            if matches!(message, WM_KEYDOWN | WM_KEYUP)
                && source.originId == IMO_HARDWARE
                && pressed(VK_SPACE) == down
                && GetFocus() == window
                && GetForegroundWindow() == window
                && ![
                    VK_SHIFT,
                    VK_CONTROL,
                    VK_MENU,
                    VK_LWIN,
                    VK_RWIN,
                    VK_LBUTTON,
                    VK_RBUTTON,
                    VK_MBUTTON,
                    VK_XBUTTON1,
                    VK_XBUTTON2,
                ]
                .into_iter()
                .any(pressed)
            {
                DISPATCH.set(Dispatch::Space);
            } else {
                stop("invalid_start");
            }
            return;
        }
        let Some(at) = dispatch else {
            return stop("clock");
        };
        let sample = if key {
            Sample::key(down, l.0, GetKeyState(VK_SHIFT.0 as i32) < 0, at)
        } else {
            Sample::button(down, l.0, w.0, at)
        };
        DISPATCH.set(Dispatch::Observed(sample));
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        guard::CLAIM | guard::CHECK => return query(window, message == guard::CLAIM),
        WM_PAINT => paint::draw(window, paint::Panel::Lab(STATE.get(), PANEL.get()), stop),
        WM_ERASEBKGND => return LRESULT(1),
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP | WM_LBUTTONDOWN | WM_LBUTTONUP
        | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_XBUTTONDOWN
        | WM_XBUTTONUP => {
            input(window, message, w, l);
            if matches!(message, WM_XBUTTONDOWN | WM_XBUTTONUP) {
                return LRESULT(1);
            }
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL
            if matches!(STATE.get(), State::Pressed | State::Ready(_)) =>
        {
            stop("invalid_start")
        }
        WM_CONTEXTMENU | WM_CHAR | WM_SYSCHAR => {}
        WM_CLOSE | WM_DESTROY | WM_ENDSESSION => stop("closed"),
        WM_QUERYENDSESSION => {
            stop("session");
            return LRESULT(1);
        }
        WM_WTSSESSION_CHANGE | WM_POWERBROADCAST => stop("session"),
        WM_DISPLAYCHANGE | WM_DPICHANGED => stop("display"),
        WM_WINDOWPOSCHANGING if STATE.get().deadline().is_some() => stop("geometry"),
        WM_KILLFOCUS | WM_CANCELMODE | WM_CAPTURECHANGED | WM_MOUSELEAVE | WM_ENTERSIZEMOVE
        | WM_ENTERMENULOOP | WM_SYSCOMMAND => stop("focus"),
        WM_ACTIVATE if w.0 as u16 == WA_INACTIVE as u16 => stop("focus"),
        WM_ACTIVATEAPP | WM_ENABLE | WM_SHOWWINDOW if w.0 == 0 => stop("focus"),
        // SAFETY: the OS supplied the original arguments to our own procedure.
        _ => return unsafe { DefWindowProcW(window, message, w, l) },
    }
    LRESULT(0)
}

struct Window(HWND, fn(&'static str));

impl Drop for Window {
    fn drop(&mut self) {
        (self.1)("closed");
        // SAFETY: stop answering claims before releasing our window on this thread.
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.0);
            let _ = DestroyWindow(self.0);
        }
    }
}

fn show((width, height): (u32, u32), seconds: u32) -> Result<Window> {
    PANEL.set((Counts::default(), seconds));
    create(
        guard::CLASS,
        w!("Remoteman – HID-Messfenster"),
        Some(procedure),
        stop,
        (0, 0, width as i32, height as i32),
        SW_SHOW,
    )
}

fn create(
    name: PCWSTR,
    title: PCWSTR,
    procedure: WNDPROC,
    stop: fn(&'static str),
    (x, y, width, height): (i32, i32, i32, i32),
    how: SHOW_WINDOW_CMD,
) -> Result<Window> {
    // SAFETY: one borderless client with no children, menu or capture. The
    // class, notification registration and pump belong to the same thread.
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: procedure,
            hInstance: GetModuleHandleW(None)?.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: name,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_thread().into());
        }
        let window = Window(
            CreateWindowExW(
                Default::default(),
                name,
                title,
                WS_POPUP,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(class.hInstance),
                None,
            )?,
            stop,
        );
        WTSRegisterSessionNotification(window.0, NOTIFY_FOR_THIS_SESSION)?;
        let _ = ShowWindow(window.0, how);
        ensure!(
            InvalidateRect(Some(window.0), None, false).as_bool()
                && UpdateWindow(window.0).as_bool(),
            "could not display the local prompt"
        );
        Ok(window)
    }
}

fn pump(
    window: HWND,
    size: (u32, u32),
    seconds: u32,
    hz: i64,
    capture: &mut Capture,
) -> Result<&'static str> {
    // SAFETY: MSG.time and GetTickCount share the wrapping millisecond clock.
    let visible = unsafe { GetTickCount() };
    let tick = || guard::tick().context("QPC failed");
    let start_by = tick()? + 60 * hz;
    let mut check_at = 0;
    let mut painted = State::Prompt;
    loop {
        check_host();
        let now = tick()?;
        let state = STATE.get();
        if let State::Stopped(reason) = state {
            return Ok(reason);
        }
        if let Some(end) = state.deadline() {
            if now >= end {
                stop("timeout");
                continue;
            }
            if now >= check_at {
                if !guard::focused(window, size, None) {
                    stop("scope");
                    continue;
                }
                check_at = now + hz / 40;
            }
            let panel = (capture.counts, ((end - now + hz - 1) / hz) as u32);
            if panel != PANEL.get() || painted != state {
                painted = state;
                PANEL.set(panel);
                // SAFETY: repaint only this window, coalescing rapid changes.
                unsafe {
                    let _ = InvalidateRect(Some(window), None, false);
                }
            }
        } else if now >= start_by {
            stop("no_start");
            continue;
        }

        let mut msg = MSG::default();
        // SAFETY: dequeue on our UI thread only. PeekMessage may also call
        // the procedure synchronously. Check termination again afterwards.
        unsafe {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                ensure!(
                    MsgWaitForMultipleObjectsEx(None, 20, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
                        != WAIT_FAILED,
                    "message wait failed"
                );
                continue;
            }
            let get = tick()?;
            if msg.message == WM_QUIT {
                stop("closed");
            }
            if matches!(STATE.get(), State::Stopped(_)) || msg.hwnd != window {
                continue;
            }
            DISPATCH.set(Dispatch::Pending(window, msg.message));
            DispatchMessageW(&msg);
            match DISPATCH.take() {
                Dispatch::Space => {
                    let down = msg.message == WM_KEYDOWN;
                    let local = (msg.time.wrapping_sub(visible) as i32) > 0
                        && get < start_by
                        && guard::focused(window, size, Some((msg.pt.x, msg.pt.y)));
                    if local && !down {
                        TrackMouseEvent(&mut TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: window,
                            ..Default::default()
                        })?;
                    }
                    let end = get + i64::from(seconds) * hz;
                    STATE.set(STATE.get().space(down, local, msg.lParam.0, end));
                }
                Dispatch::Observed(sample) => {
                    if !guard::focused(window, size, sample.point) {
                        stop("scope");
                    } else if matches!(STATE.get(), State::Active(end) if sample.dispatch < end)
                        && !capture.record(get, sample)
                    {
                        stop("capture_limit");
                    }
                }
                _ => {}
            }
        }
    }
}

pub(super) fn run() -> Result<()> {
    let mode = crate::mode(std::env::args_os().skip(1), guard::MAX_SECONDS)
        .context("Usage: hid-receiver.exe [--desktop | --relative] [SECONDS (1..240)]")?;
    // SAFETY: set physical pixels before creating the only window.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    // SAFETY: the receiver only runs in its own unlocked console session.
    ensure!(
        guard::local_session(unsafe { GetCurrentProcessId() }) && guard::input_desktop(),
        "need the unlocked local console on the Default input desktop"
    );
    let seconds = match mode {
        crate::Mode::Desktop(seconds) => return desktop_window::run(seconds, false),
        crate::Mode::Relative(seconds) => return desktop_window::run(seconds, true),
        crate::Mode::Lab(seconds) => seconds,
    };
    let hz = guard::frequency().context("QPC frequency unavailable")?;
    let size = guard::screen().context("need one unconfined monitor at (0,0)")?;
    let mut capture = Capture::default();
    let window = show(size, seconds)?;
    let result = pump(window.0, size, seconds, hz, &mut capture);
    drop(window);
    let out = std::io::BufWriter::new(std::io::stdout().lock());
    capture.write(out, hz, size, result.as_ref().copied().unwrap_or("error"))?;
    let reason = result?;
    ensure!(
        matches!(reason, "esc" | "timeout"),
        "receiver stopped ({reason})"
    );
    Ok(())
}
