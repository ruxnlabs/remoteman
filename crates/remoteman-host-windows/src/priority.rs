//! Win32 thread priority and best-effort MMCSS (`avrt.dll`) registration for real-time capture,
//! encoding, input, and audio threads so heavy AAA game CPU load never starves streaming.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, HIGH_PRIORITY_CLASS, SetPriorityClass, SetThreadPriority,
    THREAD_PRIORITY_HIGHEST,
};
use windows::core::{BOOL, HSTRING, PCWSTR, s, w};

type AvSetFn = unsafe extern "system" fn(PCWSTR, *mut u32) -> HANDLE;
type AvRevertFn = unsafe extern "system" fn(HANDLE) -> BOOL;
type D3dkmtSetProcSchedPriFn = unsafe extern "system" fn(HANDLE, u32) -> i32;

const D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH: u32 = 4;
const D3DKMT_SCHEDULINGPRIORITYCLASS_REALTIME: u32 = 5;

fn d3dkmt_set_proc_sched_priority() -> Option<D3dkmtSetProcSchedPriFn> {
    static API: OnceLock<Option<D3dkmtSetProcSchedPriFn>> = OnceLock::new();
    *API.get_or_init(|| {
        // SAFETY: `gdi32.dll` stays loaded for the process lifetime.
        unsafe {
            let module = LoadLibraryW(w!("gdi32.dll")).ok()?;
            let sym = GetProcAddress(module, s!("D3DKMTSetProcessSchedulingPriorityClass"))?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, D3dkmtSetProcSchedPriFn>(sym))
        }
    })
}

/// Raise the host process to `HIGH_PRIORITY_CLASS` and request real-time (falling back to high)
/// GPU scheduling priority via `D3DKMTSetProcessSchedulingPriorityClass` so AAA game load cannot
/// starve `convert_p010_cs`, QUIC I/O, or mouse threads.
pub fn boost_process_priority() {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the calling process.
    let cpu_priority = unsafe {
        match SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS) {
            Ok(()) => "high",
            Err(e) => {
                tracing::warn!("could not raise process priority class: {e}");
                "unchanged"
            }
        }
    };
    let gpu_scheduling = match d3dkmt_set_proc_sched_priority() {
        Some(set_sched) => {
            // SAFETY: `GetCurrentProcess` is valid for the call; non-zero NTSTATUS falls back cleanly.
            let proc = unsafe { GetCurrentProcess() };
            if unsafe { set_sched(proc, D3DKMT_SCHEDULINGPRIORITYCLASS_REALTIME) } == 0 {
                "realtime"
            } else if unsafe { set_sched(proc, D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH) } == 0 {
                "high"
            } else {
                "unchanged"
            }
        }
        None => "unavailable",
    };
    tracing::info!(cpu_priority, gpu_scheduling, "process priority boosted");
}

struct AvrtApi {
    set: AvSetFn,
    revert: AvRevertFn,
}

fn avrt() -> Option<&'static AvrtApi> {
    static API: OnceLock<Option<AvrtApi>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: `avrt.dll` is a standard Windows multimedia class scheduler DLL; if absent or
        // missing either symbol, MMCSS is skipped gracefully. The module handle stays loaded for
        // the process lifetime so resolved function pointers remain valid.
        unsafe {
            let module = LoadLibraryW(w!("avrt.dll")).ok()?;
            let set = GetProcAddress(module, s!("AvSetMmThreadCharacteristicsW"))?;
            let revert = GetProcAddress(module, s!("AvRevertMmThreadCharacteristics"))?;
            Some(AvrtApi {
                set: std::mem::transmute::<unsafe extern "system" fn() -> isize, AvSetFn>(set),
                revert: std::mem::transmute::<unsafe extern "system" fn() -> isize, AvRevertFn>(revert),
            })
        }
    })
    .as_ref()
}

/// Active MMCSS registration for the current thread. Reverted on drop (must drop on the same
/// thread that created it; `HANDLE` is `!Send`).
pub struct MmcssGuard {
    handle: HANDLE,
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if !self.handle.0.is_null() && self.handle != INVALID_HANDLE_VALUE {
            if let Some(api) = avrt() {
                // SAFETY: `self.handle` was returned by `AvSetMmThreadCharacteristicsW` on this
                // thread and has not been reverted yet.
                unsafe {
                    let _ = (api.revert)(self.handle);
                }
            }
        }
    }
}

/// Raise the calling thread to `THREAD_PRIORITY_HIGHEST` and best-effort register it with MMCSS
/// under `mmcss_task` (e.g. `"Games"` or `"Pro Audio"`). Fails silently if unavailable.
pub fn boost_current_thread(mmcss_task: Option<&str>) -> Option<MmcssGuard> {
    // SAFETY: `GetCurrentThread` returns a pseudo-handle valid for the calling thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let task = mmcss_task?;
    let api = avrt()?;
    let wide = HSTRING::from(task);
    let mut task_index = 0u32;
    // SAFETY: `wide` is NUL-terminated for the call and `task_index` is a valid out-parameter.
    let handle = unsafe { (api.set)(PCWSTR(wide.as_ptr()), &mut task_index) };
    if handle.0.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    Some(MmcssGuard { handle })
}

/// Boost the current input backend thread once on its first input event, keeping the MMCSS guard
/// in thread-local storage so it reverts cleanly when the thread exits.
pub fn boost_input_thread_once() {
    thread_local! {
        static BOOSTED: Cell<bool> = const { Cell::new(false) };
        static GUARD: RefCell<Option<MmcssGuard>> = const { RefCell::new(None) };
    }
    BOOSTED.with(|flag| {
        if !flag.get() {
            flag.set(true);
            let guard = boost_current_thread(Some("Games"));
            GUARD.with(|slot| *slot.borrow_mut() = guard);
        }
    });
}
