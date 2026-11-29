//! Keeps the PC awake while a device is connected: no sleep and no screens off for want of
//! input. A power request (`PowerCreateRequest`) rather than `SetThreadExecutionState`: a request
//! belongs to the handle, not to a thread, so it works from the service's host (SYSTEM, in the
//! console's session) and ends when the handle is closed, whichever thread does it. `powercfg
//! /requests` lists it under its reason text.

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Power::{PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, PowerSetRequest};
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::core::PWSTR;

/// `POWER_REQUEST_CONTEXT_VERSION`.
const VERSION: u32 = 0;
/// The reason Windows shows beside the request.
const REASON: &str = "remoteman: a device is connected";

/// While this lives, the PC stays awake. Dropping it lets the PC sleep again.
pub struct Awake(HANDLE);

// SAFETY: a power request handle may be used from any thread.
unsafe impl Send for Awake {}

impl Awake {
    pub fn new() -> Option<Self> {
        let mut reason: Vec<u16> = REASON.encode_utf16().chain(Some(0)).collect();
        let context = REASON_CONTEXT { Version: VERSION, Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(reason.as_mut_ptr()) } };
        // SAFETY: the context and its text are ours and outlive the call, which copies them.
        let handle = match unsafe { PowerCreateRequest(&context) } {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!("couldn't ask Windows to keep this PC awake: {e}");
                return None;
            }
        };
        let mut kept = Vec::new();
        for (what, name) in [(PowerRequestSystemRequired, "the PC"), (PowerRequestDisplayRequired, "the screens")] {
            // SAFETY: the handle is ours.
            match unsafe { PowerSetRequest(handle, what) } {
                Ok(()) => kept.push(name),
                Err(e) => tracing::warn!("couldn't keep {name} awake: {e}"),
            }
        }
        if kept.is_empty() {
            // SAFETY: ours.
            let _ = unsafe { CloseHandle(handle) };
            return None;
        }
        tracing::info!("a device is connected: {} kept awake until it leaves", kept.join(" and "));
        Some(Self(handle))
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: the handle is ours; clearing is optional (closing ends the requests) but
        // makes the end exact.
        unsafe {
            let _ = PowerClearRequest(self.0, PowerRequestSystemRequired);
            let _ = PowerClearRequest(self.0, PowerRequestDisplayRequired);
            let _ = CloseHandle(self.0);
        }
        tracing::info!("no device is connected: the PC may sleep again");
    }
}

/// How long the user's session has had no input, and the active power plan's display timeout
/// (on mains power; 0 = never), in seconds. `None` if Windows wouldn't say.
pub fn idle_and_timeout() -> Option<(u32, u32)> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::core::GUID;
    #[link(name = "powrprof")]
    unsafe extern "system" {
        fn PowerGetActiveScheme(root: *mut core::ffi::c_void, scheme: *mut *mut GUID) -> u32;
        fn PowerReadACValueIndex(root: *mut core::ffi::c_void, scheme: *const GUID, subgroup: *const GUID, setting: *const GUID, value: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    // GUID_VIDEO_SUBGROUP and GUID_VIDEO_POWERDOWN_TIMEOUT.
    const VIDEO: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
    const TIMEOUT: GUID = GUID::from_u128(0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e);
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: `last` says its size.
    if !unsafe { GetLastInputInfo(&mut last) }.as_bool() {
        return None;
    }
    // SAFETY: no arguments.
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount() };
    let idle = now.wrapping_sub(last.dwTime) / 1000;
    let mut scheme: *mut GUID = std::ptr::null_mut();
    // SAFETY: Windows allocates the scheme's GUID, freed here with LocalFree as documented.
    let timeout = unsafe {
        if PowerGetActiveScheme(std::ptr::null_mut(), &mut scheme) != 0 || scheme.is_null() {
            return None;
        }
        let mut value = 0u32;
        let r = PowerReadACValueIndex(std::ptr::null_mut(), scheme, &VIDEO, &TIMEOUT, &mut value);
        LocalFree(scheme as *mut _);
        if r != 0 {
            return None;
        }
        value
    };
    Some((idle, timeout))
}

/// Have the PC's displays gone dark for want of input (the session idle at least as long as
/// the plan's display timeout)? Then Windows composes nothing, the driver's monitor included,
/// and no frame would come.
pub fn displays_asleep() -> Option<(u32, u32)> {
    idle_and_timeout().filter(|(idle, timeout)| *timeout > 0 && idle >= timeout)
}

/// Turn the displays back on: the display-idle timer reset, and an input that doesn't move the
/// pointer (an absolute move to where it is), which is what wakes a display that is already
/// off (a display-required request only keeps one from going off).
pub fn wake_displays() {
    use windows::Win32::System::Power::{ES_DISPLAY_REQUIRED, SetThreadExecutionState};
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};
    // Input goes to the desktop that takes it.
    crate::desk::follow();
    // SAFETY: plain calls; the input array lives through SendInput.
    unsafe {
        let _ = SetThreadExecutionState(ES_DISPLAY_REQUIRED);
        let mut at = windows::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut at).is_err() {
            return;
        }
        let (left, top, width, height) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        let unit = |v: i32, from: i32, size: i32| (((v - from) as i64 * 65535 + (size as i64 - 1) / 2) / (size as i64 - 1).max(1)) as i32;
        let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: unit(at.x, left, width), dy: unit(at.y, top, height), dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, ..Default::default() } } };
        SendInput(&[input], size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A normal-user process may hold the request; it is released on drop.
    #[test]
    fn a_request_can_be_made_and_released() {
        let awake = Awake::new();
        assert!(awake.is_some());
        drop(awake);
    }

    /// Idle time and the display timeout can be read by a normal user.
    #[test]
    fn idle_and_timeout_can_be_read() {
        assert!(idle_and_timeout().is_some());
    }
}
