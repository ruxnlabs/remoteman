#[path = "device.rs"]
mod device;

use crate::plan::{A, B, Held, Message, Mode, Pixel, Run, START, Screen, State, Step, Trace};
use crate::{VIEWER_COMPARISON, VIEWER_TRIAL};
use anyhow::{Context, Result, bail, ensure};
use std::cell::Cell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_FAILED, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    ClientToScreen, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DrawTextW, EndPaint, FillRect,
    GetSysColor, GetSysColorBrush, InvalidateRect, PAINTSTRUCT, SetBkMode, SetTextColor,
    TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::{
    GetThreadDesktop, GetUserObjectInformationW, UOI_IO,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::{
    GetCurrentInputMessageSource, IMDT_KEYBOARD, IMDT_MOUSE, IMO_HARDWARE, IMO_INJECTED,
    INPUT_MESSAGE_SOURCE,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Error, w};

const CLIENT: Pixel = Pixel(640, 360);
const LIMIT: Duration = Duration::from_secs(1);
const STEP_LIMIT: Duration = Duration::from_millis(150);

#[derive(Clone, Copy)]
enum Source {
    LocalStart,
    ViewerConsent,
    Trial(Mode),
}

#[derive(Clone, Copy, Default)]
enum Dispatch {
    #[default]
    Idle,
    Pending(MSG, Source),
    Entered(i64),
}

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State::Idle) };
    static RUN: Cell<Option<Run>> = const { Cell::new(None) };
    static DISPATCH: Cell<Dispatch> = const { Cell::new(Dispatch::Idle) };
}

fn qpc() -> Result<i64> {
    let mut tick = 0;
    // SAFETY: the counter is written to a live i64.
    unsafe { QueryPerformanceCounter(&mut tick)? };
    Ok(tick)
}

fn rect(Pixel(x, y): Pixel, dx: i32, dy: i32) -> RECT {
    RECT {
        left: x - dx,
        top: y - dy,
        right: x + dx + 1,
        bottom: y + dy + 1,
    }
}

fn paint(window: HWND) {
    // SAFETY: WM_PAINT on the owning thread, with paired BeginPaint and EndPaint.
    unsafe {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(window, &mut paint);
        let label = |center, text: &str| {
            let mut line: Vec<_> = text.encode_utf16().collect();
            DrawTextW(
                dc,
                &mut line,
                &mut rect(center, 318, 12),
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        };
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
        if VIEWER_COMPARISON {
            label(
                Pixel(320, 32),
                "12 Ziehgesten mit Umschalt von A nach B    6 × SendInput und 6 × HID",
            );
        } else if VIEWER_TRIAL {
            label(
                Pixel(320, 32),
                "HID-Test    Die Testgeste von A nach B erfolgt automatisch.",
            );
        } else if let Some(run) = RUN.get() {
            label(
                Pixel(320, 32),
                &format!(
                    "Versuch {}/{}   {:?}   Umschalt + linke Maustaste von A nach B",
                    run.number, run.total, run.mode
                ),
            );
        }
        let prompt = if VIEWER_TRIAL {
            match STATE.get() {
                State::Confirmed | State::SpaceDown => {
                    "2 von 2    Leertaste kurz drücken und loslassen."
                }
                State::Started if VIEWER_COMPARISON => {
                    "Vergleich läuft. Bitte Maus und Tastatur ruhen lassen."
                }
                State::Started => "HID-Test läuft.",
                _ => {
                    "1 von 2    Auf START zeigen. Kurz Return (Enter) rechts neben den Buchstaben drücken."
                }
            }
        } else {
            "Zeiger in START stellen und Leertaste drücken und loslassen."
        };
        label(Pixel(320, 62), prompt);
        label(
            Pixel(320, 86),
            if VIEWER_COMPARISON {
                "Die Geste läuft automatisch. Esc bricht den gesamten Vergleich ab."
            } else if VIEWER_TRIAL {
                "Umschalt übernimmt der Treiber. Esc bricht ab."
            } else {
                "Danach Maus und Tastatur ruhen lassen. Esc bricht ab."
            },
        );
        let brush = GetSysColorBrush(COLOR_HIGHLIGHT);
        for (p, name) in [(A, "A  Drücken"), (B, "B  Loslassen")] {
            FillRect(dc, &rect(p, 14, 1), brush);
            FillRect(dc, &rect(p, 1, 14), brush);
            label(Pixel(p.0, p.1 + 34), name);
        }
        if VIEWER_TRIAL && STATE.get() != State::Started {
            label(
                Pixel(320, 246),
                "Nicht klicken. Ein Mausklick bricht den Test ab.",
            );
            // Mark a hover area instead of drawing a push button.
            for dx in [-68, 68] {
                FillRect(dc, &rect(Pixel(START.0 + dx, START.1), 0, 20), brush);
            }
            for dy in [-20, 20] {
                FillRect(dc, &rect(Pixel(START.0, START.1 + dy), 68, 0), brush);
            }
        } else {
            FillRect(dc, &rect(START, 68, 20), brush);
            SetTextColor(dc, COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT)));
        }
        label(
            START,
            if STATE.get() == State::Started {
                "Bitte warten"
            } else {
                "START"
            },
        );
        let _ = EndPaint(window, &paint);
    }
}

fn dispatch_input(msg: &MSG, source: Source) -> Result<i64> {
    DISPATCH.set(Dispatch::Pending(*msg, source));
    // SAFETY: dispatch the original MSG on this thread. No borrow of
    // the trace or the trial is passed through the callback.
    unsafe { DispatchMessageW(msg) };
    match DISPATCH.take() {
        Dispatch::Entered(at) => Ok(at),
        _ => bail!("input source or window dispatch unconfirmed"),
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let tick = qpc().ok();
    // SAFETY: called by USER on the thread that owns the window. Only latch
    // state here. The message loop owns all resources and all submissions.
    unsafe {
        if let Dispatch::Pending(msg, expected) = DISPATCH.get() {
            // Claim this slot once. A sent message or nested callback cannot
            // stand in for the one just removed from our own queue.
            DISPATCH.set(Dispatch::Idle);
            let mut source = INPUT_MESSAGE_SOURCE::default();
            let device = if matches!(message, WM_KEYDOWN | WM_KEYUP) {
                IMDT_KEYBOARD
            } else {
                IMDT_MOUSE
            };
            let origin = match expected {
                Source::LocalStart | Source::Trial(Mode::Hid) => IMO_HARDWARE,
                Source::ViewerConsent | Source::Trial(_) => IMO_INJECTED,
            };
            if let Some(at) = tick
                && msg.hwnd == window
                && msg.message == message
                && msg.wParam == w
                && msg.lParam == l
                && InSendMessageEx(None) == ISMEX_NOSEND
                && GetCurrentInputMessageSource(&mut source).is_ok()
                && source.deviceType == device
                && source.originId == origin
            {
                if matches!(expected, Source::LocalStart | Source::ViewerConsent) {
                    let focused = device == IMDT_KEYBOARD
                        && GetForegroundWindow() == window
                        && GetFocus() == window
                        && IsWindowVisible(window).as_bool()
                        && IsWindowEnabled(window).as_bool()
                        && !IsIconic(window).as_bool()
                        && GetCapture().is_invalid();
                    let down = message == WM_KEYDOWN;
                    let repeat = l.0 & 0xffff != 1 || (down && l.0 & (1 << 30) != 0);
                    let space = w.0 == VK_SPACE.0 as usize;
                    let enter = w.0 == VK_RETURN.0 as usize;
                    STATE.set(match expected {
                        Source::ViewerConsent if VIEWER_TRIAL && (enter || space) => {
                            STATE.get().viewer(enter, down, focused, repeat)
                        }
                        Source::LocalStart if !VIEWER_TRIAL && space => {
                            STATE.get().space(down, focused, repeat)
                        }
                        _ => State::Stop,
                    });
                }
                DISPATCH.set(Dispatch::Entered(at));
                return LRESULT(0);
            }
            STATE.set(State::Stop);
        }
        match message {
            WM_PAINT => paint(window),
            WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST => STATE.set(State::Stop),
            WM_CAPTURECHANGED if STATE.get() == State::Releasing && l.0 == 0 => {}
            WM_CLOSE | WM_DESTROY | WM_KILLFOCUS | WM_CANCELMODE | WM_CAPTURECHANGED
            | WM_DISPLAYCHANGE | WM_DPICHANGED | WM_POWERBROADCAST | WM_SYSCOMMAND
            | WM_ENDSESSION => STATE.set(State::Stop),
            WM_QUERYENDSESSION => {
                STATE.set(State::Stop);
                return LRESULT(1);
            }
            WM_ACTIVATEAPP | WM_ENABLE | WM_SHOWWINDOW if w.0 == 0 => STATE.set(State::Stop),
            WM_WINDOWPOSCHANGING if STATE.get() != State::Idle => STATE.set(State::Stop),
            _ => return DefWindowProcW(window, message, w, l),
        }
        LRESULT(0)
    }
}

fn console(session: u32) -> bool {
    // SAFETY: read-only local queries. Never attach to or select a desktop.
    unsafe {
        session != 0
            && session != u32::MAX
            && session == WTSGetActiveConsoleSessionId()
            && GetSystemMetrics(SM_REMOTESESSION) == 0
            && GetSystemMetrics(SM_REMOTECONTROL) == 0
    }
}

fn size() -> Result<Pixel> {
    // SAFETY: this process uses physical pixels.
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        ensure!(
            GetSystemMetrics(SM_CMONITORS) == 1
                && GetSystemMetrics(SM_XVIRTUALSCREEN) == 0
                && GetSystemMetrics(SM_YVIRTUALSCREEN) == 0
                && GetSystemMetrics(SM_CXVIRTUALSCREEN) == w
                && GetSystemMetrics(SM_CYVIRTUALSCREEN) == h
                && (800..=16384).contains(&w)
                && (600..=16384).contains(&h)
                && GetSystemMetrics(SM_SWAPBUTTON) == 0,
            "need one monitor and normal mouse buttons"
        );
        let mut clip = RECT::default();
        GetClipCursor(&mut clip)?;
        ensure!(
            clip == RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h
            },
            "cursor is confined"
        );
        Ok(Pixel(w, h))
    }
}

fn geometry(window: HWND) -> Result<Screen> {
    let size = size()?;
    let mut origin = POINT::default();
    let mut client = RECT::default();
    // SAFETY: output pointers are writable and the window belongs to this thread.
    unsafe {
        GetClientRect(window, &mut client)?;
        ensure!(
            ClientToScreen(window, &mut origin).as_bool(),
            "client origin unavailable"
        );
    }
    ensure!(
        client.right == CLIENT.0
            && client.bottom == CLIENT.1
            && origin.x >= 0
            && origin.y >= 0
            && origin.x + CLIENT.0 <= size.0
            && origin.y + CLIENT.1 <= size.1,
        "client not fully on screen"
    );
    Ok(Screen {
        size,
        origin: Pixel(origin.x, origin.y),
    })
}

struct Lab {
    window: HWND,
    session: u32,
    mode: Mode,
    screen: Screen,
    deadline: Instant,
    from_b: bool,
}

fn local(session: u32) -> bool {
    if !console(session) {
        return false;
    }
    // SAFETY: this thread borrows its current desktop only for this
    // synchronous query. The test never switches desktops.
    unsafe {
        let Ok(desktop) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let mut active = BOOL(0);
        let mut size = 0;
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_IO,
            Some((&raw mut active).cast()),
            size_of::<BOOL>() as u32,
            Some(&mut size),
        )
        .is_ok()
            && size == size_of::<BOOL>() as u32
            && active.as_bool()
    }
}

impl Lab {
    fn focused(&self) -> Result<()> {
        let w = self.window;
        // SAFETY: only query this thread's window and capture state.
        unsafe {
            ensure!(
                STATE.get() == State::Started
                    && local(self.session)
                    && GetForegroundWindow() == w
                    && GetFocus() == w
                    && GetCapture() == w
                    && IsWindowVisible(w).as_bool()
                    && IsWindowEnabled(w).as_bool()
                    && !IsIconic(w).as_bool(),
                "cancelled, focus/capture lost or console changed"
            );
        }
        ensure!(Instant::now() < self.deadline, "run timed out");
        Ok(())
    }

    fn guard(&self, step: Step, held: Held) -> Result<()> {
        self.focused()?;
        ensure!(
            geometry(self.window)? == self.screen,
            "window or monitor changed"
        );
        let Pixel(x, y) = self.screen.origin;
        // SAFETY: check current state only. GetCursorInfo writes the sized struct.
        unsafe {
            let mut cursor = CURSORINFO {
                cbSize: size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            GetCursorInfo(&mut cursor)?;
            let p = cursor.ptScreenPos;
            let at = Pixel(p.x - x, p.y - y);
            ensure!(
                cursor.flags == CURSOR_SHOWING
                    && at.safe_in_trial(self.mode, step, self.from_b)
                    && WindowFromPoint(p) == self.window,
                "move pointer into START before Space, then leave it still"
            );
            for Pixel(cx, cy) in [A, B, START] {
                ensure!(
                    WindowFromPoint(POINT {
                        x: x + cx,
                        y: y + cy
                    }) == self.window,
                    "a target is covered"
                );
            }
            let pressed = |key: VIRTUAL_KEY| GetAsyncKeyState(key.0 as i32) < 0;
            ensure!(
                !(VIEWER_TRIAL && pressed(VK_RETURN))
                    && ![
                        VK_SPACE,
                        VK_ESCAPE,
                        VK_CONTROL,
                        VK_MENU,
                        VK_RSHIFT,
                        VK_LWIN,
                        VK_RWIN,
                        VK_RBUTTON,
                        VK_MBUTTON,
                        VK_XBUTTON1,
                        VK_XBUTTON2
                    ]
                    .into_iter()
                    .any(pressed)
                    && pressed(VK_LBUTTON) == held.left.is_some()
                    && pressed(VK_SHIFT) == held.shift,
                "unexpected key or button held"
            );
        }
        self.focused()
    }

    fn measure(&self, trace: &mut Trace) -> Result<()> {
        // Capture itself can generate a move. Drain it before the first
        // timestamp, while still requiring an idle pointer over START.
        let settle = Instant::now() + Duration::from_millis(20);
        while let Some((msg, _)) = next(self.window, settle, Some(self))? {
            ensure!(msg.hwnd == self.window, "unexpected recipient");
            match msg.message {
                WM_MOUSEMOVE
                    if msg.wParam.0 == 0
                        && Pixel::from_message(msg.lParam.0).safe_in_trial(
                            self.mode,
                            Step::ShiftDown,
                            self.from_b,
                        ) => {}
                WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST => {
                    bail!("input during start")
                }
                _ => {
                    // SAFETY: this window's queued messages only.
                    unsafe { DispatchMessageW(&msg) };
                }
            }
        }
        self.guard(Step::ShiftDown, Held::default())?;
        let mut trial = device::Trial::new(self)?;
        for &step in self.mode.calls() {
            let by = Instant::now() + STEP_LIMIT;
            let submitted = trial
                .submit(step)
                .with_context(|| format!("submit {step:?}"))?;
            trace.submit(step, submitted).map_err(anyhow::Error::msg)?;
            // Separate must confirm A before the positionless press. Its
            // submission gap is reported separately from the press time.
            while !trace.received(step) {
                let (msg, at) = next(self.window, by, Some(self))?
                    .with_context(|| format!("missing {step:?}"))?;
                self.receive(&msg, at, trace)?;
            }
        }
        // Catch late repeats without another submission.
        let tail = Instant::now() + Duration::from_millis(50);
        while let Some((msg, at)) = next(self.window, tail, Some(self))? {
            self.receive(&msg, at, trace)?;
        }
        ensure!(trace.complete(), "incomplete trial");
        // Confirm that both devices are neutral and the cursor is still at B.
        self.guard(Step::ShiftUp, Held::default())
    }

    fn receive(&self, msg: &MSG, at: i64, trace: &mut Trace) -> Result<()> {
        let w = msg.wParam.0;
        let l = msg.lParam.0;
        ensure!(msg.hwnd == self.window, "unexpected recipient");
        match msg.message {
            WM_KEYDOWN | WM_KEYUP if w == VK_SHIFT.0 as usize && (l >> 16) & 0x1ff == 0x2a => {}
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {}
            WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST => {
                bail!("cancelled by other input")
            }
            _ => {
                // SAFETY: only messages dequeued on this window's owning thread.
                unsafe { DispatchMessageW(msg) };
                return self.focused();
            }
        }
        let dispatch = dispatch_input(msg, Source::Trial(self.mode))?;
        let message = match msg.message {
            WM_KEYDOWN | WM_KEYUP => {
                // SAFETY: queue state for the just-dequeued message.
                let (shift, left) = unsafe {
                    (
                        GetKeyState(VK_SHIFT.0 as i32) < 0,
                        GetKeyState(VK_LBUTTON.0 as i32) < 0,
                    )
                };
                Message {
                    step: if msg.message == WM_KEYDOWN {
                        Step::ShiftDown
                    } else {
                        Step::ShiftUp
                    },
                    at,
                    dispatch,
                    pixel: None,
                    shift,
                    left,
                    repeat: l & 0xffff != 1 || (msg.message == WM_KEYDOWN && l & (1 << 30) != 0),
                }
            }
            _ => {
                // MK_SHIFT and MK_LBUTTON belong to the message, unlike the
                // current cursor or asynchronous keyboard state.
                const MK_SHIFT: usize = 0x04;
                const MK_LBUTTON: usize = 0x01;
                ensure!(
                    w & !(MK_SHIFT | MK_LBUTTON) == 0,
                    "unexpected mouse modifiers"
                );
                let pixel = Pixel::from_message(l);
                Message {
                    step: match msg.message {
                        WM_LBUTTONDOWN => Step::Press,
                        WM_LBUTTONUP => Step::Release,
                        _ => trace.movement(pixel),
                    },
                    at,
                    dispatch,
                    pixel: Some(pixel),
                    shift: w & MK_SHIFT != 0,
                    left: w & MK_LBUTTON != 0,
                    repeat: false,
                }
            }
        };
        trace.observe(message).map_err(anyhow::Error::msg)?;
        self.focused()
    }
}

// One pump, no hooks, worker threads or sleeping while input is waiting.
fn next(window: HWND, by: Instant, lab: Option<&Lab>) -> Result<Option<(MSG, i64)>> {
    let mut msg = MSG::default();
    loop {
        ensure!(STATE.get() != State::Stop, "cancelled");
        if let Some(lab) = lab {
            lab.focused()?;
        }
        let remaining = by.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        // SAFETY: retrieve messages from the calling thread only. PeekMessageW
        // can also call the window procedure synchronously (including focus loss).
        unsafe {
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let at = qpc()?;
                ensure!(
                    msg.message != WM_QUIT && STATE.get() != State::Stop,
                    "window closed or cancelled"
                );
                // The queue also serves thread messages and Windows helper
                // windows (for example IME). Pump their housekeeping without
                // ever using their input for confirmation or measurement.
                if msg.hwnd != window {
                    if matches!(
                        msg.message,
                        WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST | WM_INPUT
                            | WM_POINTERUPDATE..=WM_POINTERLEAVE | WM_TOUCH
                    ) {
                        bail!("input directed to another window");
                    }
                    if !msg.hwnd.is_invalid() {
                        DispatchMessageW(&msg);
                    }
                    continue;
                }
                return Ok(Some((msg, at)));
            }
            ensure!(STATE.get() != State::Stop, "cancelled");
            let ms = remaining
                .as_millis()
                .clamp(1, if lab.is_some() { 10 } else { 30000 }) as u32;
            ensure!(
                MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
                    != WAIT_FAILED,
                "message wait failed"
            );
        }
    }
}

struct Window(HWND);

impl Window {
    fn repaint(&self) -> Result<()> {
        // SAFETY: force a fresh prompt or busy indicator on our visible HWND.
        unsafe {
            ensure!(
                InvalidateRect(Some(self.0), None, true).as_bool()
                    && UpdateWindow(self.0).as_bool(),
                "could not display targets"
            );
        }
        Ok(())
    }

    fn start(&self, run: Run, session: u32, screen: Screen) -> Result<()> {
        ensure!(
            STATE.get() == State::Idle && local(session),
            "cancelled or console changed before start"
        );
        RUN.set(Some(run));
        self.repaint()?;
        // MSG.time and GetTickCount use the same wrapping millisecond clock.
        // Each prompt requires a fresh gesture after the prompt was painted.
        let mut visible = unsafe { GetTickCount() };
        let mut by = Instant::now() + Duration::from_secs(if VIEWER_TRIAL { 120 } else { 30 });
        while STATE.get() != State::Started {
            let (msg, _) = next(self.0, by, None)?.context("start prompt timed out")?;
            ensure!(msg.hwnd == self.0, "unexpected recipient");
            match msg.message {
                WM_MOUSEMOVE if msg.wParam.0 == 0 && STATE.get() == State::Idle => continue,
                WM_KEYDOWN | WM_KEYUP
                    if msg.wParam.0 == VK_SPACE.0 as usize
                        || (VIEWER_TRIAL && msg.wParam.0 == VK_RETURN.0 as usize) =>
                {
                    let Pixel(x, y) = screen.origin;
                    let at = Pixel(msg.pt.x - x, msg.pt.y - y);
                    // SAFETY: only the point carried by this queued key event.
                    ensure!(
                        (msg.time.wrapping_sub(visible) as i32) > 0
                            && local(session)
                            && at.safe_before(run.mode, Step::ShiftDown)
                            && unsafe { WindowFromPoint(msg.pt) } == self.0,
                        "tap Space in the visible START field for each trial"
                    );
                    if VIEWER_TRIAL {
                        ensure!(
                            run.number == 1
                                && if VIEWER_COMPARISON {
                                    run.mode == Mode::Array && run.total == 12
                                } else {
                                    run.mode == Mode::Hid && run.total == 1
                                },
                            "unexpected viewer trial"
                        );
                        dispatch_input(&msg, Source::ViewerConsent)?;
                        if STATE.get() == State::Confirmed {
                            self.repaint()?;
                            // SAFETY: compare queued timestamps on the same thread.
                            visible = unsafe { GetTickCount() };
                            by = Instant::now() + Duration::from_secs(15);
                        }
                    } else {
                        dispatch_input(&msg, Source::LocalStart)?;
                    }
                    continue;
                }
                WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST => {
                    if VIEWER_TRIAL {
                        // Only the category and prompt are useful. Never log the key or cursor.
                        let input = match msg.message {
                            WM_MOUSEMOVE => "pointer movement",
                            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => "wheel",
                            WM_MOUSEFIRST..=WM_MOUSELAST => "mouse button",
                            _ => "keyboard",
                        };
                        let prompt = match STATE.get() {
                            State::Confirmed | State::SpaceDown => 2,
                            _ => 1,
                        };
                        bail!("cancelled at prompt {prompt} by {input}")
                    }
                    bail!("cancelled by other input")
                }
                _ => {}
            }
            // SAFETY: remaining messages belong to this window and thread.
            unsafe { DispatchMessageW(&msg) };
        }
        self.repaint()?;
        ensure!(geometry(self.0)? == screen, "window or monitor changed");
        // SAFETY: capture only for this trial, after a fresh foreground start.
        unsafe {
            ensure!(
                STATE.get() == State::Started
                    && local(session)
                    && GetFocus() == self.0
                    && GetForegroundWindow() == self.0
                    && GetCapture().is_invalid(),
                "need foreground focus and free mouse capture"
            );
            let _ = SetCapture(self.0);
        }
        Ok(())
    }

    fn trial(
        &self,
        run: Run,
        session: u32,
        screen: Screen,
        trace: &mut Trace,
        series: &mut Option<Instant>,
    ) -> Result<()> {
        let from_b = VIEWER_COMPARISON && run.number > 1;
        if !from_b {
            self.start(run, session, screen)?;
            if VIEWER_COMPARISON {
                *series = Some(Instant::now() + Duration::from_secs(4));
                eprintln!("consent=viewer origin=IMO_INJECTED prompts=2 mode=ABBA trials=12");
            } else if VIEWER_TRIAL {
                eprintln!("consent=viewer origin=IMO_INJECTED prompts=2 mode=Hid trials=1");
            }
        }
        let limit = Instant::now() + LIMIT;
        let lab = Lab {
            window: self.0,
            session,
            mode: run.mode,
            screen,
            deadline: if VIEWER_COMPARISON {
                limit.min(series.context("unconfirmed comparison")?)
            } else {
                limit
            },
            from_b,
        };
        if run.needs_hid_probe() {
            // After the first local start, before any input. The probe sends
            // no report and holds no handle during Array or between trials.
            lab.guard(Step::ShiftDown, Held::default())?;
            drop(device::open_device().context("ABBA requires an available HID lab device")?);
        }
        lab.measure(trace)?;
        if VIEWER_COMPARISON {
            // measure() verified neutral controls at B. Retain the same capture
            // and require exactly B again before the next Shift and press.
            lab.focused()?;
            let origin = if run.mode == Mode::Hid {
                "IMO_HARDWARE"
            } else {
                "IMO_INJECTED"
            };
            eprintln!(
                "trial={} mode={:?} origin={} shift=up left=up",
                run.number, run.mode, origin
            );
            if run.number < run.total {
                return Ok(());
            }
        }
        // The device handle is closed. Accept only our own synchronous
        // release to no successor. All other capture changes remain terminal.
        lab.focused()?;
        STATE.set(State::Releasing);
        // SAFETY: only release our own capture on the window thread.
        unsafe {
            ReleaseCapture()?;
            ensure!(
                STATE.get() == State::Releasing && GetCapture().is_invalid(),
                "capture changed or cancelled"
            );
        }
        STATE.set(State::Idle);
        if VIEWER_COMPARISON {
            eprintln!("comparison=complete trials=12");
        } else if VIEWER_TRIAL {
            eprintln!("trial=complete origin=IMO_HARDWARE shift=up left=up");
        }
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: Trial already released its controls. Never release someone else's capture.
        unsafe {
            if GetCapture() == self.0 {
                let _ = ReleaseCapture();
            }
            let _ = DestroyWindow(self.0);
        }
    }
}

fn show() -> Result<Window> {
    let Pixel(width, height) = size()?;
    // SAFETY: class, title and window belong to the pump thread.
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: GetModuleHandleW(None)?.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: w!("RemotemanHidLabWindow"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_thread().into());
        }
        let style = WS_CAPTION | WS_SYSMENU;
        let mut r = RECT {
            right: CLIENT.0,
            bottom: CLIENT.1,
            ..Default::default()
        };
        AdjustWindowRectExForDpi(&mut r, style, false, Default::default(), GetDpiForSystem())?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        ensure!(w <= width && h <= height, "window does not fit");
        let title = if VIEWER_COMPARISON {
            w!("Remoteman  |  SendInput und HID im Vergleich")
        } else if VIEWER_TRIAL {
            w!("Remoteman  |  HID-Einzeltest im Viewer")
        } else {
            w!("Remoteman  |  Lokaler Eingabetest")
        };
        let window = Window(CreateWindowExW(
            Default::default(),
            class.lpszClassName,
            title,
            style,
            (width - w) / 2,
            (height - h) / 2,
            w,
            h,
            None,
            None,
            Some(class.hInstance),
            None,
        )?);
        let _ = ShowWindow(window.0, SW_SHOW);
        Ok(window)
    }
}

pub fn run() -> Result<()> {
    const USAGE: &str =
        "Usage: hid-lab.exe separate|array|combined|hid  or  hid-lab.exe abba [1|2|3]";
    let args = std::env::args_os().skip(1);
    let runs = if VIEWER_COMPARISON {
        Run::viewer_compare(args).context("Usage: hid-viewer-compare.exe abba")?
    } else if VIEWER_TRIAL {
        vec![Run::viewer_once(args).context("Usage: hid-viewer-trial.exe once")?]
    } else {
        Run::schedule(args).context(USAGE)?
    };
    let mut session = 0;
    let mut frequency = 0;
    // SAFETY: set DPI awareness before window creation. Only query our own session.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session)?;
        QueryPerformanceFrequency(&mut frequency)?;
    }
    ensure!(
        console(session) && frequency > 0,
        "local console and QPC required"
    );
    let window = show()?;
    let screen = geometry(window.0)?;
    let mut series = None;
    for run in runs {
        let mut trace = Trace::new(run);
        if let Err(error) = window.trial(run, session, screen, &mut trace, &mut series) {
            drop(window);
            trace.write(
                std::io::stdout().lock(),
                frequency,
                screen,
                Some(&format!("{error:#}")),
            )?;
            return Err(error);
        }
        trace.write(std::io::stdout().lock(), frequency, screen, None)?;
    }
    Ok(())
}
