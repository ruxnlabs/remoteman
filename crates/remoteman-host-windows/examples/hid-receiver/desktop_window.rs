//! Passive tests share a foreground window with no lab query handler or start key.
#[path = "raw.rs"]
mod raw;

use super::{create, paint};
use crate::desktop::{Origin, Sources};
use crate::{desktop, guard, relative};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::cell::Cell;
use std::io::Write;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WAIT_FAILED, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_SHIFT, VK_XBUTTON1,
    VK_XBUTTON2,
};
use windows::Win32::UI::Input::{
    GetCurrentInputMessageSource, IMDT_KEYBOARD, IMDT_MOUSE, IMO_HARDWARE, IMO_INJECTED,
    INPUT_MESSAGE_SOURCE,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const MK_LBUTTON: usize = 1;
const MK_SHIFT: usize = 4;

#[derive(Clone, Copy, PartialEq)]
enum Trial {
    Desktop(desktop::Trial),
    Relative(relative::Trial),
}

#[derive(Clone, Copy, Default)]
enum Dispatch {
    #[default]
    Idle,
    Pending(u32),
    Observed(Origin),
}

thread_local! {
    static STOP: Cell<Option<&'static str>> = const { Cell::new(None) };
    static DISPATCH: Cell<Dispatch> = const { Cell::new(Dispatch::Idle) };
    static PANEL: Cell<(Trial, u32, bool)> = Cell::new((Trial::Desktop(Default::default()), 0, false));
}

fn stop(reason: &'static str) {
    STOP.set(STOP.get().or(Some(reason)));
}

// Only classify a message dispatched by our pump. Neither the origin nor
// the device type identifies a particular mouse, keyboard or operator.
fn source(message: u32, key: bool) {
    let mut info = INPUT_MESSAGE_SOURCE::default();
    // SAFETY: this is the callback for our own window on its UI thread.
    unsafe {
        if !matches!(DISPATCH.take(), Dispatch::Pending(m) if m == message)
            || InSendMessageEx(None) != ISMEX_NOSEND
        {
            return;
        }
        let origin = if GetCurrentInputMessageSource(&mut info).is_ok()
            && info.deviceType == if key { IMDT_KEYBOARD } else { IMDT_MOUSE }
        {
            match info.originId {
                IMO_HARDWARE => Origin::Hardware,
                IMO_INJECTED => Origin::Injected,
                _ => Origin::Unknown,
            }
        } else {
            Origin::Unknown
        };
        DISPATCH.set(Dispatch::Observed(origin));
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_PAINT => {
            let (trial, seconds, done) = PANEL.get();
            let panel = match trial {
                Trial::Desktop(t) => paint::Panel::Desktop(t, seconds, done),
                Trial::Relative(t) => paint::Panel::Relative(t, seconds, done),
            };
            paint::draw(window, panel, stop);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_KEYDOWN | WM_SYSKEYDOWN if w.0 == VK_ESCAPE.0 as usize => stop("esc"),
        WM_KEYDOWN | WM_KEYUP if w.0 == VK_SHIFT.0 as usize => source(message, true),
        WM_LBUTTONDOWN | WM_LBUTTONUP => source(message, false),
        WM_MOUSEMOVE if w.0 & MK_LBUTTON != 0 && w.0 & MK_SHIFT != 0 => source(message, false),
        WM_CLOSE | WM_DESTROY | WM_ENDSESSION => stop("closed"),
        WM_QUERYENDSESSION => {
            stop("session");
            return LRESULT(1);
        }
        WM_WTSSESSION_CHANGE | WM_POWERBROADCAST => stop("session"),
        WM_DISPLAYCHANGE | WM_DPICHANGED => stop("display"),
        WM_KILLFOCUS | WM_CANCELMODE | WM_CAPTURECHANGED | WM_ENTERSIZEMOVE | WM_ENTERMENULOOP => {
            stop("focus")
        }
        WM_ACTIVATE if w.0 as u16 == WA_INACTIVE as u16 => stop("focus"),
        WM_ACTIVATEAPP | WM_ENABLE | WM_SHOWWINDOW if w.0 == 0 => stop("focus"),
        WM_APP..=0xbfff => {}
        // SAFETY: let Windows handle ordinary user activation of the window.
        _ => return unsafe { DefWindowProcW(window, message, w, l) },
    }
    LRESULT(0)
}

fn focused(window: HWND) -> bool {
    // SAFETY: read only our own queue's focus and the foreground HWND.
    unsafe { GetFocus() == window && GetForegroundWindow() == window }
}

fn controls_released(window: HWND, trial: &Trial) -> bool {
    let controls = match trial {
        Trial::Desktop(_) => &[VK_LBUTTON, VK_SHIFT][..],
        Trial::Relative(_) => &[VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2],
    };
    // SAFETY: only the relevant controls in our focused message queue.
    focused(window)
        && guard::input_desktop()
        && controls
            .iter()
            .all(|key| unsafe { GetKeyState(key.0 as i32) >= 0 })
}

fn pump(window: HWND, seconds: u32, trial: &mut Trial) -> Result<&'static str> {
    let deadline = Instant::now() + Duration::from_secs(seconds.into());
    let mut confirm = None;
    let mut active = false;
    let mut raw_ready = false;
    let mut check_at = Instant::now();
    loop {
        if let Some(reason) = STOP.get() {
            return Ok(reason);
        }
        let now = Instant::now();
        // The user activates this window with the first click. Do not steal
        // focus on launch or try to recover it after a focus change.
        let focus = focused(window);
        if active && !focus {
            return Ok("focus");
        }
        active |= focus;
        let refresh = now >= check_at;
        if refresh {
            // SAFETY: only inspect our own window and current console.
            if !unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() }
                || !guard::input_desktop()
                || guard::console_logon().is_none()
            {
                return Ok("scope");
            }
            check_at = now + Duration::from_millis(100);
        }
        let complete = match trial {
            Trial::Desktop(t) => t.complete(),
            Trial::Relative(t) => t.complete(),
        };
        let done = complete && controls_released(window, trial);
        if done {
            let end = confirm.get_or_insert(now + Duration::from_millis(1500));
            if now >= *end || now >= deadline {
                return Ok("complete");
            }
        } else {
            confirm = None;
        }
        if now >= deadline {
            if let Trial::Relative(t) = trial
                && !t.matched()
            {
                return Ok("no_matching_device");
            }
            return Ok("timeout");
        }
        // The activating press may have gone to the previous foreground
        // window. Wait for neutral buttons before starting the raw trial.
        if matches!(trial, Trial::Relative(_)) && !raw_ready {
            raw_ready = controls_released(window, trial);
        }
        let left = (deadline - now).as_secs_f64().ceil() as u32;
        let panel = (*trial, left, done);
        // Coalesce the high-rate raw motion counters into the scope refresh.
        if (refresh || matches!(trial, Trial::Desktop(_))) && panel != PANEL.get() {
            PANEL.set(panel);
            // SAFETY: only repaint this client, including the confirmation.
            unsafe {
                ensure!(
                    InvalidateRect(Some(window), None, false).as_bool()
                        && UpdateWindow(window).as_bool(),
                    "could not repaint desktop test"
                );
            }
        }
        let mut msg = MSG::default();
        // SAFETY: only dispatch our window's dequeued messages on this
        // thread, without translating keystrokes to characters.
        unsafe {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                ensure!(
                    MsgWaitForMultipleObjectsEx(None, 20, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
                        != WAIT_FAILED,
                    "message wait failed"
                );
                continue;
            }
            if msg.message == WM_QUIT {
                stop("closed");
            }
            if msg.hwnd != window {
                continue;
            }
            if let Trial::Relative(t) = trial {
                if raw_ready
                    && STOP.get().is_none()
                    && focused(window)
                    && matches!(msg.message, WM_INPUT | WM_INPUT_DEVICE_CHANGE)
                {
                    if !guard::input_desktop() {
                        stop("scope");
                    } else if Instant::now() >= deadline {
                        stop("timeout");
                    } else if let Some(reason) = raw::observe(t, &msg) {
                        stop(reason);
                    }
                }
                // Always reach DefWindowProcW for WM_INPUT, including errors.
                DispatchMessageW(&msg);
                continue;
            }
            if STOP.get().is_some() {
                continue;
            }
            if focused(window) {
                DISPATCH.set(Dispatch::Pending(msg.message));
            }
            DispatchMessageW(&msg);
        }
        let (Trial::Desktop(trial), Dispatch::Observed(origin)) = (&mut *trial, DISPATCH.take())
        else {
            continue;
        };
        if STOP.get().is_some() || !focused(window) || !guard::input_desktop() {
            stop("focus");
            continue;
        }
        if Instant::now() >= deadline {
            return Ok("timeout");
        }
        let shift = msg.wParam.0 & MK_SHIFT != 0;
        match msg.message {
            WM_KEYDOWN | WM_KEYUP => trial.shift(
                msg.message == WM_KEYDOWN,
                msg.lParam.0 & (1 << 30) != 0,
                origin,
            ),
            WM_LBUTTONDOWN | WM_LBUTTONUP => trial.button(
                msg.message == WM_LBUTTONDOWN,
                shift,
                msg.lParam.0 as u32,
                origin,
            ),
            WM_MOUSEMOVE => trial.motion(
                msg.lParam.0 as u32,
                msg.wParam.0 & MK_LBUTTON != 0,
                shift,
                origin,
            ),
            _ => {}
        }
    }
}

pub(super) fn run(seconds: u32, relative: bool) -> Result<()> {
    guard::console_logon().context("need a signed-in local desktop")?;
    // SAFETY: physical primary display extent. Leave the desktop visible
    // around the client and let the user give it focus normally.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    ensure!(w > 0 && h > 0, "primary display unavailable");
    let mut trial = if relative {
        Trial::Relative(Default::default())
    } else {
        Trial::Desktop(Default::default())
    };
    PANEL.set((trial, seconds, false));
    let window = create(
        w!("RemotemanDesktopReceiver.v1"),
        w!("Remoteman – Passiver Eingabetest"),
        Some(procedure),
        stop,
        (w / 10, h / 10, w * 4 / 5, h * 4 / 5),
        SW_SHOWNOACTIVATE,
    )?;
    if relative {
        raw::register(Some(window.0)).context("could not register foreground raw mouse input")?;
    }
    let result = pump(window.0, seconds, &mut trial);
    if relative {
        let _ = raw::register(None);
    }
    let reason = result.as_ref().copied().unwrap_or("error");
    // A lost focus or session leaves the final queue state unconfirmed.
    let released = match trial {
        Trial::Desktop(t) => t.released(),
        Trial::Relative(t) => t.released(),
    };
    let no_stuck = released
        && match reason {
            "complete" => true, // verified throughout the visible confirmation
            "esc" | "timeout" => controls_released(window.0, &trial),
            _ => false,
        };
    drop(window);
    let summary = match trial {
        Trial::Desktop(t) => desktop_summary(t, reason, no_stuck),
        Trial::Relative(t) => json!({
            "mode": "relative", "reason": reason, "success": reason == "complete",
            "report4_caps": t.matched(), "caps_unavailable": t.caps_unavailable,
            "other_relative": t.other_relative, "other_absolute": t.other_absolute,
            "relative_moves": t.relative_moves, "absolute_packets": t.absolute_packets,
            "left": t.left, "right": t.right, "up": t.up, "down": t.down,
            "wheel_up": t.wheel_up, "wheel_down": t.wheel_down,
            "button_down": t.button_down, "button_up": t.button_up,
            "click_before_motion": t.click_before_motion,
            "clicks": t.clicks, "drags": t.drags, "no_stuck": no_stuck,
        }),
    };
    writeln!(std::io::stdout().lock(), "{summary}")?;
    result?;
    let mode = if relative { "relative" } else { "desktop" };
    ensure!(reason == "complete", "{mode} test stopped ({reason})");
    Ok(())
}

fn desktop_summary(t: desktop::Trial, reason: &str, no_stuck: bool) -> serde_json::Value {
    let sources =
        |s: Sources| json!({"hardware": s.hardware, "injected": s.injected, "unknown": s.unknown});
    json!({
        "mode": "desktop", "reason": reason, "success": reason == "complete",
        "button_down": t.button_down, "button_up": t.button_up, "clicks": t.clicks,
        "shift_down": t.shift_down, "shift_up": t.shift_up,
        "shift_at_press": t.shift_at_press, "shift_at_release": t.shift_at_release,
        "drag_moved": t.drag_moved, "no_stuck": no_stuck,
        "button_source": sources(t.buttons), "shift_source": sources(t.shifts),
        "drag_source": sources(t.drags),
    })
}
