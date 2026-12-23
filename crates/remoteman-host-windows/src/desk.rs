//! Where a host started by the service acts: as SYSTEM, in the console's session, on whichever
//! desktop takes input at the moment, and for whoever is signed in there.
//!
//! The sign-in screen, the lock screen and Windows' own permission prompts are on the session's
//! `Winlogon` desktop; everything else is on `Default`. `SendInput`, the cursor's place and
//! display changes act on the calling thread's desktop, and only that desktop's input reaches
//! anything, so each thread that does them first moves to the input desktop ([`follow`]). Only
//! a SYSTEM process may open `Winlogon`: a host run any other way stays on its own desktop, as
//! it always did. A thread can't move while it has windows or hooks on its desktop; the
//! threads that call [`follow`] have none.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, ImpersonateLoggedOnUser, RevertToSelf, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop, UOI_IO, UOI_NAME,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, OpenProcessToken};
use windows::core::{BOOL, PWSTR};

struct OwnedDesktop(HDESK);

impl Drop for OwnedDesktop {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: owned desktop handle, closed when replaced or when the thread exits.
            let _ = unsafe { CloseDesktop(self.0) };
        }
    }
}

thread_local! {
    /// The desktop this thread was last moved to, by name, with its owned handle (closed when
    /// replaced or on thread exit so short-lived worker threads never leak HDESKs).
    static ON: RefCell<Option<(String, OwnedDesktop)>> = const { RefCell::new(None) };
}

/// `GENERIC_ALL` for a desktop: what reading, writing and switching to it need.
const ALL: u32 = 0x1000_0000;

fn name_of(desk: HDESK) -> Option<String> {
    let mut buffer = [0u16; 64];
    let mut needed = 0u32;
    // SAFETY: the buffer is ours and its size in bytes is said.
    unsafe { GetUserObjectInformationW(HANDLE(desk.0), UOI_NAME, Some(buffer.as_mut_ptr() as *mut c_void), (buffer.len() * 2) as u32, Some(&mut needed)) }.ok()?;
    Some(String::from_utf16_lossy(&buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())]))
}

/// Move this thread to the desktop that takes input now, if it isn't there already. Says the
/// desktop's name (`Default`, `Winlogon`), or `None` where the input desktop can't be opened
/// (any process but SYSTEM, at the sign-in screen), in which case the thread stays where it is.
pub fn follow() -> Option<String> {
    // SAFETY: plain call; the handle is closed below or kept in `ON`.
    let input = unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(ALL)) }.ok()?;
    let Some(name) = name_of(input) else {
        // SAFETY: ours.
        let _ = unsafe { CloseDesktop(input) };
        return None;
    };
    ON.with(|on| {
        let mut on = on.borrow_mut();
        if on.as_ref().is_some_and(|(was, _)| *was == name) {
            // SAFETY: ours; the thread keeps the one it is on.
            let _ = unsafe { CloseDesktop(input) };
            return Some(name);
        }
        // SAFETY: a desktop handle with the rights it needs.
        match unsafe { SetThreadDesktop(input) } {
            Ok(()) => {
                let thread = std::thread::current().name().unwrap_or("?").to_string();
                match on.replace((name.clone(), OwnedDesktop(input))) {
                    Some((was, _old)) => {
                        tracing::info!(thread, from = was, to = name, "a thread moved to the input desktop");
                    }
                    None if name != "Default" => tracing::info!(thread, to = name, "a thread moved to the input desktop"),
                    None => {}
                }
                Some(name)
            }
            Err(e) => {
                tracing::info!(thread = std::thread::current().name().unwrap_or("?"), desktop = name, "a thread couldn't move to the input desktop: {e}");
                // SAFETY: ours.
                let _ = unsafe { CloseDesktop(input) };
                None
            }
        }
    })
}

/// An owned OpenInputDesktop handle from a retiring session worker. Windows
/// cannot close it while its thread is attached. The handler drops it after join.
pub struct RetiredDesktop(OwnedDesktop);

// SAFETY: this process owns the handle. Only the handler closes it after join.
unsafe impl Send for RetiredDesktop {}

pub fn retire_worker() -> Option<RetiredDesktop> {
    ON.take().map(|(_, owned)| RetiredDesktop(owned))
}

/// Keep the same W11 name lifetime. Report which check actually ran, even
/// when a full desktop selection after an inconclusive query failed.
pub fn follow_for_input() -> (Option<String>, &'static str) {
    thread_local! {
        static FAST: bool = crate::input::default_on(std::env::var("RM_INPUT_DESKTOP_FAST").ok().as_deref());
    }
    select_input(FAST.with(|fast| *fast), thread_input, follow)
}

fn thread_input() -> Option<(HDESK, BOOL, u32)> {
    // SAFETY: GetThreadDesktop lends us the calling thread's desktop. Never close
    // or retain this handle. Both output buffers live through the synchronous call.
    unsafe {
        let current = GetThreadDesktop(GetCurrentThreadId()).ok()?;
        let mut io = BOOL(0);
        let mut needed = 0;
        GetUserObjectInformationW(
            HANDLE(current.0), UOI_IO, Some((&raw mut io).cast()), size_of::<BOOL>() as u32, Some(&mut needed),
        ).ok()?;
        Some((current, io, needed))
    }
}

fn select_input(
    fast: bool,
    query: impl FnOnce() -> Option<(HDESK, BOOL, u32)>,
    full: impl FnOnce() -> Option<String>,
) -> (Option<String>, &'static str) {
    if !fast {
        return (full(), "full");
    }
    let confirmed = ON.with(|on| {
        let on = on.borrow();
        let (name, bound) = on.as_ref()?;
        let (current, io, needed) = query()?;
        (bound.0 == current && needed == size_of::<BOOL>() as u32 && io == BOOL(1)).then(|| name.clone())
    });
    // follow() may mutably borrow ON, switch desktops and close the old handle.
    if confirmed.is_some() { (confirmed, "fast") } else { (full(), "fallback") }
}

#[cfg(test)]
mod input_desktop_tests {
    use super::*;

    fn desktop(id: usize) -> HDESK {
        HDESK(std::ptr::without_provenance_mut(id))
    }

    #[test]
    fn input_defaults_can_be_disabled_and_invalid_values_use_the_full_path() {
        assert!(crate::input::default_on(None));
        assert!(crate::input::default_on(Some("1")));
        for value in ["", "0", "true", "01", "1 "] {
            assert!(!crate::input::default_on(Some(value)));
        }
        ON.set(Some(("Default".into(), OwnedDesktop(desktop(1)))));
        let selected = select_input(false, || panic!("unexpected query"), || Some("Winlogon".into()));
        assert_eq!(selected, (Some("Winlogon".into()), "full"));
        std::mem::forget(ON.take());
    }

    #[test]
    fn uncertain_results_always_run_full_selection_and_propagate_failure() {
        ON.set(Some(("Default".into(), OwnedDesktop(desktop(1)))));
        for result in [
            None,
            Some((desktop(2), BOOL(1), 4)),
            Some((desktop(1), BOOL(0), 4)),
            Some((desktop(1), BOOL(1), 0)),
            Some((desktop(1), BOOL(1), 8)),
            Some((desktop(1), BOOL(2), 4)),
        ] {
            let mut called = false;
            let selected = select_input(true, || result, || {
                called = true;
                None
            });
            assert!(called);
            assert_eq!(selected, (None, "fallback"));
        }
        std::mem::forget(ON.take());
    }

    #[test]
    fn every_send_needs_fresh_confirmation_on_its_own_thread() {
        let positive = || Some((desktop(1), BOOL(1), 4));
        let bind = || {
            ON.set(Some(("Default".into(), OwnedDesktop(desktop(1)))));
            Some("Default".into())
        };
        assert_eq!(select_input(true, || panic!("unbound"), bind), (Some("Default".into()), "fallback"));
        assert_eq!(select_input(true, positive, || panic!("confirmed")), (Some("Default".into()), "fast"));
        std::thread::spawn(move || {
            assert_eq!(select_input(true, positive, || None), (None, "fallback"));
        }).join().unwrap();
        let switch = || {
            std::mem::forget(ON.replace(Some(("Winlogon".into(), OwnedDesktop(desktop(2))))));
            Some("Winlogon".into())
        };
        assert_eq!(select_input(true, || Some((desktop(1), BOOL(0), 4)), switch), (Some("Winlogon".into()), "fallback"));
        assert_eq!(select_input(true, || Some((desktop(2), BOOL(1), 4)), || panic!("confirmed")), (Some("Winlogon".into()), "fast"));
        std::mem::forget(ON.take());
    }
}

/// The SID, as text, of a token's user.
fn sid_of(token: HANDLE) -> Option<String> {
    // SAFETY: the buffer outlives the reads of it; the text is LocalAlloc'd and freed here.
    unsafe {
        let mut size = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        let mut buffer = vec![0u8; size as usize];
        GetTokenInformation(token, TokenUser, Some(buffer.as_mut_ptr() as *mut c_void), size, &mut size).ok()?;
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let sid = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0 as *mut c_void)));
        sid
    }
}

/// The SID, as text, of the user this process runs as.
pub fn own_sid() -> Option<String> {
    // SAFETY: the token is ours and closed here.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let sid = sid_of(token);
        let _ = CloseHandle(token);
        sid
    }
}

/// Is this process SYSTEM (started by the service)?
pub fn is_system() -> bool {
    own_sid().as_deref() == Some("S-1-5-18")
}

struct RevertGuard;

impl Drop for RevertGuard {
    fn drop(&mut self) {
        // SAFETY: paired with a successful ImpersonateLoggedOnUser on this thread.
        let _ = unsafe { RevertToSelf() };
    }
}

/// Run `work` while impersonating the active console user when running as SYSTEM (or directly
/// when already running as a normal user). Returns `None` if running as SYSTEM with nobody signed
/// in or if impersonation fails.
pub fn as_console_user<T>(work: impl FnOnce() -> T) -> Option<T> {
    if !is_system_cached() {
        return Some(work());
    }
    let token = console_user()?;
    // SAFETY: valid primary user token for the active console session; RevertGuard restores
    // SYSTEM identity even if `work` unwinds.
    unsafe { ImpersonateLoggedOnUser(token.0) }.ok()?;
    let _revert = RevertGuard;
    Some(work())
}

/// The token of the user signed in at the console, if anyone is (SYSTEM only). Closed on drop.
pub struct UserToken(pub HANDLE);

impl Drop for UserToken {
    fn drop(&mut self) {
        // SAFETY: ours.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn console_user() -> Option<UserToken> {
    // SAFETY: plain calls; the token is handed to the caller, who closes it.
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if session == u32::MAX {
            return None;
        }
        let mut token = HANDLE::default();
        WTSQueryUserToken(session, &mut token).ok()?;
        Some(UserToken(token))
    }
}

/// The SID, as text, of the user signed in at the console (SYSTEM only).
pub fn console_user_sid() -> Option<String> {
    console_user().and_then(|t| sid_of(t.0))
}

/// Is this session at its lock screen, or (for a host the service started) at the sign-in
/// screen with nobody signed in? Windows draws both on the main display only. (Not the input
/// desktop: Windows puts the lock screen's picture on the user's own desktop, and moves to
/// `Winlogon` only while a password is typed.)
pub fn locked() -> bool {
    use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SESSION, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx};
    if is_system_cached() && console_user().is_none() {
        return true;
    }
    // SAFETY: the buffer is Windows' and freed here; read as the type it is for this class.
    unsafe {
        let mut buffer = PWSTR::null();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buffer, &mut bytes).is_err() || buffer.is_null() {
            return false;
        }
        let info = &*(buffer.0 as *const WTSINFOEXW);
        // WTS_SESSIONSTATE_LOCK is 0, UNLOCK 1, UNKNOWN 0xFFFFFFFF.
        let locked = info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags == 0;
        WTSFreeMemory(buffer.0 as *mut c_void);
        locked
    }
}

/// The name of the user of this session (signed in, or last signed in at its lock screen).
pub fn user_name() -> Option<String> {
    use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SESSION, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName};
    // SAFETY: the buffer is Windows' text and freed here.
    unsafe {
        let mut buffer = PWSTR::null();
        let mut bytes = 0u32;
        WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSUserName, &mut buffer, &mut bytes).ok()?;
        let name = buffer.to_string().ok();
        WTSFreeMemory(buffer.0 as *mut c_void);
        name.filter(|n| !n.is_empty())
    }
}

/// Lock this session (after a device that unlocked it has gone).
pub fn lock_now() -> bool {
    follow();
    // SAFETY: plain call.
    unsafe { windows::Win32::System::Shutdown::LockWorkStation() }.is_ok()
}

/// What has the keyboard on Windows' lock or sign-in screen, as far as [`unlock_with`] cares.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    /// Not asked yet.
    NotYet = 0,
    /// The box for a password or a PIN.
    PasswordBox = 1,
    /// Anything else: the picture with the clock, a message's OK button, or a desktop other
    /// than `Winlogon`.
    Other = 2,
    /// UI Automation can't be asked here.
    Unknown = 3,
}

/// Keep `now` at what has the keyboard on the `Winlogon` desktop until `done`, by asking UI
/// Automation (what a screen reader reads that screen with). The desktop's name doesn't say
/// it: with nobody signed in, the picture with the clock, the password box and Windows'
/// messages are all on `Winlogon`. This is a thread of its own that uses COM only once it is
/// on `Winlogon` and ends there, so whatever COM makes for it can't keep one of the host's
/// threads from moving later ([`follow`]).
fn watch_focus(now: &AtomicU8, done: &AtomicBool) {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
    let mut automation: Option<Option<IUIAutomation>> = None;
    let mut initialised = false;
    while !done.load(Ordering::Relaxed) {
        let focus = if follow().as_deref() != Some("Winlogon") {
            Focus::Other
        } else {
            // SAFETY: COM is initialised on this thread before it is used, and left again below.
            let automation = automation.get_or_insert_with(|| unsafe {
                initialised = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
            });
            match automation {
                None => Focus::Unknown,
                // SAFETY: plain calls on an object that is ours. (No element while the screen changes: `Other`.)
                Some(automation) => match unsafe { automation.GetFocusedElement() } {
                    Ok(element) if unsafe { element.CurrentIsPassword() }.is_ok_and(|is| is.as_bool()) => Focus::PasswordBox,
                    _ => Focus::Other,
                },
            }
        };
        now.store(focus as u8, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(automation);
    if initialised {
        // SAFETY: pairs with the CoInitializeEx above, after the last COM object is gone.
        unsafe { CoUninitialize() };
    }
}

/// Type a password into Windows' lock or sign-in screen, as its owner would at the keyboard:
/// wake the screen (Ctrl, which types nothing) until the password box has the keyboard, clear
/// it, type, Enter, and wait to see whether Windows unlocked. `Ok(false)`: still locked (a wrong
/// password; Windows' "incorrect" message is dismissed again). Only a host the service started
/// can reach that screen. The password is never logged.
pub fn unlock_with(password: &str) -> anyhow::Result<bool> {
    anyhow::ensure!(is_system_cached(), "only the service's host can reach the lock screen");
    let (now, done) = (AtomicU8::new(Focus::NotYet as u8), AtomicBool::new(false));
    std::thread::scope(|scope| {
        // Without the thread the focus stays `NotYet`, which is taken as `Unknown` below.
        let _ = std::thread::Builder::new().name("unlock focus".into()).spawn_scoped(scope, || watch_focus(&now, &done));
        let focus = || match now.load(Ordering::Relaxed) {
            1 => Focus::PasswordBox,
            2 => Focus::Other,
            3 => Focus::Unknown,
            _ => Focus::NotYet,
        };
        let unlocked = type_password(password, &focus);
        done.store(true, Ordering::Relaxed);
        unlocked
    })
}

fn type_password(password: &str, focus: &dyn Fn() -> Focus) -> anyhow::Result<bool> {
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_RETURN,
    };
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } } };
    let send = |inputs: &[INPUT]| {
        follow();
        // SAFETY: whole INPUTs and their size.
        (unsafe { SendInput(inputs, size_of::<INPUT>() as i32) }) as usize == inputs.len()
    };
    // Wake the screen until the password box has the keyboard. A locked session has its picture
    // with the clock on the user's desktop and the box on Winlogon; with nobody signed in both
    // are on Winlogon, and keys typed at the picture are lost. Where UI Automation can't be
    // asked, being on Winlogon has to do.
    let started = Instant::now();
    let mut presses = 0;
    loop {
        let on_winlogon = follow().as_deref() == Some("Winlogon");
        let known = started.elapsed() > Duration::from_secs(1);
        match focus() {
            Focus::PasswordBox => break,
            Focus::Unknown if on_winlogon => break,
            Focus::NotYet if on_winlogon && known => break,
            _ => {}
        }
        anyhow::ensure!(started.elapsed() < Duration::from_secs(5), "Windows' password box didn't come up");
        send(&[key(VK_CONTROL, false), key(VK_CONTROL, true)]);
        presses += 1;
        std::thread::sleep(Duration::from_millis(400));
    }
    tracing::info!(presses, after_ms = started.elapsed().as_millis() as u64, seen = focus() == Focus::PasswordBox, "Windows' password box has the keyboard");
    std::thread::sleep(Duration::from_millis(600));
    // Whatever is in the box already goes (Ctrl+A, Backspace), then the password and Enter.
    let a = VIRTUAL_KEY(b'A' as u16);
    send(&[key(VK_CONTROL, false), key(a, false), key(a, true), key(VK_CONTROL, true), key(VK_BACK, false), key(VK_BACK, true)]);
    let unit = |c: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wScan: c, dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    };
    // One character at a time: in one batch Windows' text controls lose all but the first word
    // (see `Event::Text` in input.rs).
    for c in password.encode_utf16() {
        anyhow::ensure!(send(&[unit(c, false), unit(c, true)]), "Windows didn't take the typing");
        std::thread::sleep(Duration::from_millis(15));
    }
    send(&[key(VK_RETURN, false), key(VK_RETURN, true)]);
    let typed_at = Instant::now();
    while typed_at.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(250));
        if !locked() {
            return Ok(true);
        }
    }
    // Wrong: Windows says so with an OK button; Enter takes it away again. Not with the box
    // back already: Enter there sends it empty, Windows answers that with a message of its own,
    // and the next try would be typed at that message.
    if focus() != Focus::PasswordBox {
        send(&[key(VK_RETURN, false), key(VK_RETURN, true)]);
    }
    Ok(false)
}

fn is_system_cached() -> bool {
    static IS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS.get_or_init(is_system)
}

/// The event the service waits on to send Windows Ctrl+Alt+Del (`SendSAS`), which a service
/// may and this host may not.
pub const SAS_EVENT: &str = r"Global\remoteman-host-sas";

/// The event the service sets when this host is to stop.
pub const STOP_EVENT: &str = r"Global\remoteman-host-stop";

/// Ask the service for Ctrl+Alt+Del. False where there is no service to ask.
pub fn secure_attention() -> bool {
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    // SAFETY: plain calls on a handle that is ours and closed here.
    unsafe {
        match OpenEventW(EVENT_MODIFY_STATE, false, &windows::core::HSTRING::from(SAS_EVENT)) {
            Ok(event) => {
                let set = SetEvent(event).is_ok();
                let _ = CloseHandle(event);
                set
            }
            Err(_) => false,
        }
    }
}
