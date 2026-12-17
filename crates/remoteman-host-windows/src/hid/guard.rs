//! Shared by the Windows host and its single-use, full-screen lab receiver.
//! Never select a desktop or activate a window. A check cannot recall an
//! already submitted report if Windows changes focus just afterwards.

use std::cell::Cell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSClientProtocolType, WTSFreeMemory,
    WTSGetActiveConsoleSessionId, WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx,
};
use windows::Win32::System::StationsAndDesktops::{
    GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, UOI_IO, UOI_NAME,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Owned, PCWSTR, PWSTR, w};

pub(crate) const CLASS: PCWSTR = w!("RemotemanHidReceiver.v1");
// Private, zero-payload queries. Only the receiver can grant a claim, once
// per process. Its reply is the original absolute QPC deadline on Windows x64.
pub(crate) const CLAIM: u32 = WM_APP + 41;
pub(crate) const CHECK: u32 = WM_APP + 42;
pub(crate) const MAX_SECONDS: u32 = 240;

pub(crate) fn tick() -> Option<i64> {
    let mut now = 0;
    // SAFETY: the output is a live i64.
    unsafe { QueryPerformanceCounter(&mut now) }.ok()?;
    Some(now)
}

pub(crate) fn frequency() -> Option<i64> {
    let mut hz = 0;
    // SAFETY: the output is a live i64.
    unsafe { QueryPerformanceFrequency(&mut hz) }.ok()?;
    (hz > 0).then_some(hz)
}

fn named(handle: HANDLE, expected: &str) -> bool {
    let mut name = [0u16; 32];
    let mut bytes = 0;
    // SAFETY: borrowed station or desktop, with the buffer size in bytes.
    unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            Some(&mut bytes),
        )
        .is_ok()
            && bytes as usize == (expected.len() + 1) * 2
            && name[expected.len()] == 0
            && String::from_utf16_lossy(&name[..expected.len()]).eq_ignore_ascii_case(expected)
    }
}

pub(crate) fn input_desktop() -> bool {
    // SAFETY: both handles are borrowed on this thread, never closed or retained.
    unsafe {
        let Ok(station) = GetProcessWindowStation() else {
            return false;
        };
        let Ok(desktop) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let mut io = BOOL(0);
        let mut bytes = 0;
        named(HANDLE(station.0), "WinSta0")
            && named(HANDLE(desktop.0), "Default")
            && GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_IO,
                Some((&raw mut io).cast()),
                size_of::<BOOL>() as u32,
                Some(&mut bytes),
            )
            .is_ok()
            && bytes == size_of::<BOOL>() as u32
            && io == BOOL(1)
    }
}

pub(crate) fn local_session(pid: u32) -> bool {
    console_session(Some(pid)).is_some()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ConsoleSession {
    id: u32,
    logon_time: i64,
    connect_time: i64,
    signed_in: bool,
}

// Require a user on the normal desktop. The lab separately checks its
// receiver's process and foreground grant.
pub(super) fn console_logon() -> Option<ConsoleSession> {
    console_session(None).filter(|session| session.signed_in)
}

fn console_session(peer: Option<u32>) -> Option<ConsoleSession> {
    // SAFETY: all queries target the current console. Inspect only the
    // session state, never copy or log account fields. Free both WTS buffers.
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        let in_session = |process| {
            let mut id = 0;
            ProcessIdToSessionId(process, &mut id).is_ok() && id == session
        };
        if matches!(session, 0 | u32::MAX)
            || !in_session(GetCurrentProcessId())
            || peer.is_some_and(|pid| !in_session(pid))
            || GetSystemMetrics(SM_REMOTESESSION) != 0
            || GetSystemMetrics(SM_REMOTECONTROL) != 0
        {
            return None;
        }
        let mut buffer = PWSTR::null();
        let mut bytes = 0;
        if WTSQuerySessionInformationW(
            None,
            session,
            WTSClientProtocolType,
            &mut buffer,
            &mut bytes,
        )
        .is_err()
            || buffer.is_null()
        {
            return None;
        }
        let console = bytes as usize == size_of::<u16>() && *buffer.0 == 0;
        WTSFreeMemory(buffer.0.cast());
        buffer = PWSTR::null();
        if !console
            || WTSQuerySessionInformationW(None, session, WTSSessionInfoEx, &mut buffer, &mut bytes)
                .is_err()
            || buffer.is_null()
        {
            return None;
        }
        let mut active = None;
        if bytes as usize >= size_of::<WTSINFOEXW>() {
            let info = &*buffer.0.cast::<WTSINFOEXW>();
            if info.Level == 1 {
                let state = &info.Data.WTSInfoExLevel1;
                active = (state.SessionId == session
                    && state.SessionState == WTSActive
                    && state.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
                    && state.LogonTime > 0)
                    .then_some(ConsoleSession {
                        id: session,
                        logon_time: state.LogonTime,
                        connect_time: state.ConnectTime,
                        signed_in: state.UserName[0] != 0,
                    });
            }
        }
        WTSFreeMemory(buffer.0.cast());
        active.filter(|_| session == WTSGetActiveConsoleSessionId())
    }
}

pub(crate) fn screen() -> Option<(u32, u32)> {
    // SAFETY: read-only geometry, in unvirtualized physical pixels.
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        let mut clip = RECT::default();
        GetClipCursor(&mut clip).ok()?;
        (AreDpiAwarenessContextsEqual(
            GetThreadDpiAwarenessContext(),
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
        .as_bool()
            && (1..=16384).contains(&w)
            && (1..=16384).contains(&h)
            && GetSystemMetrics(SM_CMONITORS) == 1
            && GetSystemMetrics(SM_XVIRTUALSCREEN) == 0
            && GetSystemMetrics(SM_YVIRTUALSCREEN) == 0
            && GetSystemMetrics(SM_CXVIRTUALSCREEN) == w
            && GetSystemMetrics(SM_CYVIRTUALSCREEN) == h
            && clip
                == RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                })
        .then_some((w as u32, h as u32))
    }
}

fn owner(window: HWND) -> Option<(u32, u32)> {
    let mut pid = 0;
    // SAFETY: numeric identity only. A recycled HWND must pass all checks again.
    let tid = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    (pid != 0 && tid != 0).then_some((pid, tid))
}

pub(crate) fn focused(window: HWND, size: (u32, u32), point: Option<(i32, i32)>) -> bool {
    let Some((pid, tid)) = owner(window) else {
        return false;
    };
    local_session(pid) && on_target(window, tid, size, point)
}

fn on_target(window: HWND, tid: u32, size: (u32, u32), point: Option<(i32, i32)>) -> bool {
    if !input_desktop() || screen() != Some(size) {
        return false;
    }
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let mut client = RECT::default();
    let mut origin = POINT::default();
    let mut cursor = POINT::default();
    // SAFETY: the GUI thread is queried without attaching to its queue.
    // A child, covering window or capture owner is never a valid destination.
    unsafe {
        let hit = |p: POINT| {
            (0..size.0 as i32).contains(&p.x)
                && (0..size.1 as i32).contains(&p.y)
                && WindowFromPoint(p) == window
        };
        GetForegroundWindow() == window
            && GetAncestor(window, GA_ROOTOWNER) == window
            && IsWindowVisible(window).as_bool()
            && IsWindowEnabled(window).as_bool()
            && !IsIconic(window).as_bool()
            && AreDpiAwarenessContextsEqual(
                GetWindowDpiAwarenessContext(window),
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            )
            .as_bool()
            && GetGUIThreadInfo(tid, &mut gui).is_ok()
            && gui.hwndActive == window
            && gui.hwndFocus == window
            && gui.hwndCapture.is_invalid()
            && gui.hwndMenuOwner.is_invalid()
            && gui.hwndMoveSize.is_invalid()
            && gui.flags.0 == 0
            && GetClientRect(window, &mut client).is_ok()
            && client
                == RECT {
                    left: 0,
                    top: 0,
                    right: size.0 as i32,
                    bottom: size.1 as i32,
                }
            && ClientToScreen(window, &mut origin).as_bool()
            && origin == POINT::default()
            && GetCursorPos(&mut cursor).is_ok()
            && hit(cursor)
            && point.is_none_or(|(x, y)| hit(POINT { x, y }))
            && GetForegroundWindow() == window
    }
}

// Trust only the installed sibling or Cargo's examples subdirectory. A
// window title, class or a public window property alone proves no identity.
fn receiver(pid: u32, previous: Option<FILETIME>) -> Option<FILETIME> {
    // SAFETY: the limited query handle is ours for just this check.
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut born = FILETIME::default();
        GetProcessTimes(
            *process,
            &mut born,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
        .ok()?;
        if let Some(previous) = previous {
            return (previous == born).then_some(born);
        }
        let mut path = vec![0u16; 32768];
        let mut n = path.len() as u32;
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut n,
        )
        .ok()?;
        let path = PathBuf::from(OsString::from_wide(&path[..n as usize]));
        let host = std::env::current_exe().ok()?;
        let dir = host.parent()?;
        (path == dir.join("hid-receiver.exe")
            || path == dir.join("examples").join("hid-receiver.exe"))
        .then_some(born)
    }
}

pub(crate) struct Scope {
    window: usize,
    pid: u32,
    tid: u32,
    born: FILETIME,
    size: (u32, u32),
    deadline: i64,
    revoked: Cell<bool>,
}

impl Scope {
    pub(crate) fn acquire(width: u32, height: u32) -> Option<Self> {
        // SAFETY: inspect only the exact foreground class before any process query.
        let window = unsafe { GetForegroundWindow() };
        let mut name = [0u16; 64];
        let n = unsafe { GetClassNameW(window, &mut name) };
        if n <= 0 || &name[..n as usize] != unsafe { CLASS.as_wide() } {
            return None;
        }
        let (pid, tid) = owner(window)?;
        let mut scope = Self {
            window: window.0 as usize,
            pid,
            tid,
            born: receiver(pid, None)?,
            size: (width, height),
            deadline: 0,
            revoked: Cell::new(false),
        };
        if !focused(window, scope.size, None) {
            return None;
        }
        scope.deadline = scope.query(CLAIM)?;
        let now = tick()?;
        let limit = now.checked_add(frequency()?.checked_mul(i64::from(MAX_SECONDS))?)?;
        (now < scope.deadline && scope.deadline <= limit && scope.valid(None)).then_some(scope)
    }

    fn query(&self, message: u32) -> Option<i64> {
        let window = HWND(self.window as _);
        // SAFETY: recheck the foreground immediately before the status query.
        if unsafe { GetForegroundWindow() } != window
            || receiver(self.pid, Some(self.born)).is_none()
            || owner(window) != Some((self.pid, self.tid))
        {
            return None;
        }
        let mut reply = 0;
        // SAFETY: bounded status request to the verified receiver only. No
        // pointers or input in either direction. A stalled pump loses consent.
        let result = unsafe {
            SendMessageTimeoutW(
                window,
                message,
                WPARAM(0),
                LPARAM(0),
                SMTO_BLOCK | SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                50,
                Some(&mut reply),
            )
        };
        (result.0 != 0 && reply != 0).then_some(reply as i64)
    }

    pub(crate) fn valid(&self, point: Option<(i32, i32)>) -> bool {
        if self.revoked.get() {
            return false;
        }
        let window = HWND(self.window as _);
        // Do the potentially slower WTS calls before sampling consent and the
        // final hit test, so Esc during those calls cannot leave a stale grant.
        let valid = local_session(self.pid)
            && self.query(CHECK) == Some(self.deadline)
            && on_target(window, self.tid, self.size, point)
            && owner(window) == Some((self.pid, self.tid))
            && tick().is_some_and(|now| now < self.deadline);
        self.revoked.set(!valid);
        valid
    }
}
