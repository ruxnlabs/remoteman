//! Virtual Xbox 360 game controllers and force-feedback rumble on Windows.
//!
//! Primary backend: **ViGEmBus** (`GUID_DEVINTERFACE_BUSENUM_VIGEM`), spoken to directly via
//! `DeviceIoControl` over the bus interface so XInput, Windows.Gaming.Input, DirectInput, and
//! Steam games see up to 4 standard Xbox 360 controllers (`pad 0..=3`) including the Guide button
//! (`0x0400`) and asynchronous motor vibration (`IOCTL_XUSB_REQUEST_NOTIFICATION`), with zero
//! non-system C dependencies.
//!
//! Fallback: when ViGEmBus is not installed and `REMOTEMAN_GAMEPAD=1` is set in the environment,
//! falls back to Windows' `InputInjector` (pad 0 only, no rumble).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use remoteman_core::Event;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, FILE_FLAG_WRITE_THROUGH,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
use windows::Gaming::Input::GamepadButtons;
use windows::UI::Input::Preview::Injection::{InjectedInputGamepadInfo, InputInjector};
use windows::core::{GUID, HSTRING, PCWSTR};

/// Called when a game drives vibration motors on virtual controller `pad` (0..=3).
pub type RumbleSink = Arc<dyn Fn(u8, u8, u8) + Send + Sync>;

/// `{96E42B22-F5E9-42F8-B043-ED0F932F014F}` (`GUID_DEVINTERFACE_BUSENUM_VIGEM`).
const GUID_VIGEM_BUS: GUID = GUID::from_u128(0x96E42B22_F5E9_42F8_B043_ED0F932F014F);
const VIGEM_COMMON_VERSION: u32 = 0x0001;
const VIGEM_TARGET_X360_WIRED: u32 = 0;

const fn ctl(function: u32, access: u32) -> u32 {
    // FILE_DEVICE_BUS_EXTENDER = 0x2a, METHOD_BUFFERED = 0
    (0x2a << 16) | (access << 14) | (function << 2)
}
const FILE_READ_ACCESS: u32 = 1;
const FILE_WRITE_ACCESS: u32 = 2;
const IOCTL_VIGEM_PLUGIN_TARGET: u32 = ctl(0x801, FILE_WRITE_ACCESS);
const IOCTL_VIGEM_UNPLUG_TARGET: u32 = ctl(0x802, FILE_WRITE_ACCESS);
const IOCTL_VIGEM_CHECK_VERSION: u32 = ctl(0x803, FILE_WRITE_ACCESS);
const IOCTL_VIGEM_WAIT_DEVICE_READY: u32 = ctl(0x804, FILE_WRITE_ACCESS);
const IOCTL_XUSB_REQUEST_NOTIFICATION: u32 = ctl(0xA01, FILE_READ_ACCESS | FILE_WRITE_ACCESS);
const IOCTL_XUSB_SUBMIT_REPORT: u32 = ctl(0xA02, FILE_WRITE_ACCESS);

const MAX_PADS: usize = 4;

#[repr(C)]
#[derive(Clone, Copy)]
struct VigemCheckVersion {
    size: u32,
    version: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VigemPluginTarget {
    size: u32,
    serial_no: u32,
    target_type: u32,
    vendor_id: u16,
    product_id: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VigemSerialRequest {
    size: u32,
    serial_no: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct XusbReport {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XusbSubmitReport {
    size: u32,
    serial_no: u32,
    report: XusbReport,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XusbRequestNotification {
    size: u32,
    serial_no: u32,
    large_motor: u8,
    small_motor: u8,
    led_number: u8,
}

const _: () = assert!(
    size_of::<VigemCheckVersion>() == 8
        && size_of::<VigemPluginTarget>() == 16
        && size_of::<VigemSerialRequest>() == 8
        && size_of::<XusbReport>() == 12
        && size_of::<XusbSubmitReport>() == 20
        && size_of::<XusbRequestNotification>() == 12
);

/// Converts normalized wire state into Xbox 360 `XUSB_REPORT` values. All 15 XInput bits (including
/// `GUIDE = 0x0400`) keep their exact bit positions.
pub(crate) fn encode_xusb(
    buttons: u16,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
) -> XusbReport {
    let trig = |v: f32| -> u8 {
        if !v.is_finite() {
            return 0;
        }
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    let axis = |v: f32| -> i16 {
        if !v.is_finite() {
            return 0;
        }
        let v = v.clamp(-1.0, 1.0);
        if v < 0.0 {
            (v * 32768.0).round().clamp(-32768.0, 0.0) as i16
        } else {
            (v * 32767.0).round().clamp(0.0, 32767.0) as i16
        }
    };
    XusbReport {
        buttons: buttons & 0xF7FF,
        left_trigger: trig(left_trigger),
        right_trigger: trig(right_trigger),
        thumb_lx: axis(left_x),
        thumb_ly: axis(left_y),
        thumb_rx: axis(right_x),
        thumb_ry: axis(right_y),
    }
}

fn find_vigem_paths() -> Vec<String> {
    let mut paths = Vec::new();
    // SAFETY: standard SetupDi device-interface enumeration.
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(Some(&GUID_VIGEM_BUS), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) else {
            return paths;
        };
        let mut index = 0u32;
        loop {
            let mut data = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(set, None, &GUID_VIGEM_BUS, index, &mut data).is_err() {
                break;
            }
            index += 1;
            let mut needed = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(set, &data, None, 0, Some(&mut needed), None);
            if needed as usize >= size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() {
                let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
                let detail = buffer.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &data, Some(detail), needed, None, None).is_ok() {
                    if let Ok(path) = PCWSTR((&raw const (*detail).DevicePath) as *const u16).to_string() {
                        paths.push(path);
                    }
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    paths
}

/// Persistent Win32 manual-reset event reused across overlapped `DeviceIoControl` calls on a
/// single owner (per target or per notification thread), avoiding `CreateEventW` / `CloseHandle`
/// kernel-handle churn on every gamepad report.
struct IoEvent(HANDLE);

// SAFETY: owned exclusively by one `VigemTarget` (accessed via `&mut self`) or one rumble thread.
unsafe impl Send for IoEvent {}

impl IoEvent {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: creating an unnamed manual-reset Win32 event.
        unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map(Self)
    }
}

impl Drop for IoEvent {
    fn drop(&mut self) {
        if !self.0.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: valid event handle owned solely by this `IoEvent`.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

fn ioctl_overlapped_with_event<T>(
    handle: HANDLE,
    event: &IoEvent,
    code: u32,
    input: *const T,
    in_size: u32,
    output: *mut c_void,
    out_size: u32,
) -> windows::core::Result<u32> {
    // SAFETY: caller ensures `input`/`output` point to live buffers of `in_size`/`out_size` bytes,
    // and `event` is not used concurrently by another overlapped I/O operation.
    unsafe {
        let _ = ResetEvent(event.0);
        let mut ov = OVERLAPPED { hEvent: event.0, ..Default::default() };
        let mut returned = 0u32;
        let res = DeviceIoControl(
            handle,
            code,
            Some(input.cast()),
            in_size,
            (!output.is_null()).then_some(output),
            out_size,
            Some(&mut returned),
            Some(&mut ov),
        );
        let ok = if res.is_ok() {
            true
        } else {
            let err = windows::core::Error::from_thread();
            if err.code() == ERROR_IO_PENDING.to_hresult() {
                GetOverlappedResult(handle, &ov, &mut returned, true).is_ok()
            } else {
                return Err(err);
            }
        };
        if ok { Ok(returned) } else { Err(windows::core::Error::from_thread()) }
    }
}

fn ioctl_overlapped<T>(
    handle: HANDLE,
    code: u32,
    input: *const T,
    in_size: u32,
    output: *mut c_void,
    out_size: u32,
) -> windows::core::Result<u32> {
    let event = IoEvent::new()?;
    ioctl_overlapped_with_event(handle, &event, code, input, in_size, output, out_size)
}

/// Shared handle to an open ViGEmBus driver instance (`hBusDevice`), wrapped in `Arc` so its
/// notification threads keep running cleanly until every pad has stopped.
struct VigemBusHandle(HANDLE);

// SAFETY: ViGEmBus handle is opened with FILE_FLAG_OVERLAPPED; concurrent DeviceIoControl calls with
// separate OVERLAPPED structs are thread-safe per Win32 documentation.
unsafe impl Send for VigemBusHandle {}
unsafe impl Sync for VigemBusHandle {}

impl VigemBusHandle {
    fn open() -> windows::core::Result<Self> {
        let paths = find_vigem_paths();
        let mut last_err = windows::core::Error::from_hresult(windows::core::HRESULT(-2147467259)); // E_FAIL
        for path in paths {
            let wide = HSTRING::from(path.as_str());
            let flags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH | FILE_FLAG_OVERLAPPED;
            // SAFETY: valid wide path string and Win32 flags.
            let res = unsafe {
                CreateFileW(
                    &wide,
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    flags,
                    None,
                )
            };
            let Ok(handle) = res else {
                last_err = res.unwrap_err();
                continue;
            };
            if handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
                continue;
            }
            let ver = VigemCheckVersion { size: size_of::<VigemCheckVersion>() as u32, version: VIGEM_COMMON_VERSION };
            if let Err(e) = ioctl_overlapped(handle, IOCTL_VIGEM_CHECK_VERSION, &ver, size_of::<VigemCheckVersion>() as u32, std::ptr::null_mut(), 0) {
                // SAFETY: valid handle owned here.
                let _ = unsafe { CloseHandle(handle) };
                last_err = e;
                continue;
            }
            return Ok(Self(handle));
        }
        Err(last_err)
    }
}

impl Drop for VigemBusHandle {
    fn drop(&mut self) {
        if !self.0.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: valid handle owned exclusively by this Arc once dropped.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

struct VigemTarget {
    bus: Arc<VigemBusHandle>,
    serial: u32,
    submit_event: IoEvent,
    stop: Arc<AtomicBool>,
    notify_thread: Option<JoinHandle<()>>,
}

impl VigemTarget {
    fn plug(bus: Arc<VigemBusHandle>, pad: u8, rumble: Option<RumbleSink>) -> windows::core::Result<Self> {
        let serial = u32::from(pad) + 1;
        let submit_event = IoEvent::new()?;
        let plugin = VigemPluginTarget {
            size: size_of::<VigemPluginTarget>() as u32,
            serial_no: serial,
            target_type: VIGEM_TARGET_X360_WIRED,
            vendor_id: 0x045E,
            product_id: 0x028E,
        };
        ioctl_overlapped_with_event(bus.0, &submit_event, IOCTL_VIGEM_PLUGIN_TARGET, &plugin, size_of::<VigemPluginTarget>() as u32, std::ptr::null_mut(), 0)?;
        let ready = VigemSerialRequest { size: size_of::<VigemSerialRequest>() as u32, serial_no: serial };
        if let Err(e) = ioctl_overlapped_with_event(bus.0, &submit_event, IOCTL_VIGEM_WAIT_DEVICE_READY, &ready, size_of::<VigemSerialRequest>() as u32, std::ptr::null_mut(), 0) {
            let _ = ioctl_overlapped_with_event(bus.0, &submit_event, IOCTL_VIGEM_UNPLUG_TARGET, &ready, size_of::<VigemSerialRequest>() as u32, std::ptr::null_mut(), 0);
            return Err(e);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let notify_thread = rumble.map(|sink| {
            let bus_t = bus.clone();
            let stop_t = stop.clone();
            std::thread::Builder::new()
                .name(format!("vigem-rumble-{pad}"))
                .spawn(move || Self::rumble_loop(bus_t, serial, pad, stop_t, sink))
                .ok()
        }).flatten();

        Ok(Self { bus, serial, submit_event, stop, notify_thread })
    }

    fn rumble_loop(bus: Arc<VigemBusHandle>, serial: u32, pad: u8, stop: Arc<AtomicBool>, sink: RumbleSink) {
        let Ok(notify_event) = IoEvent::new() else { return };
        let mut last = (0u8, 0u8);
        while !stop.load(Ordering::Relaxed) {
            let mut req = XusbRequestNotification { size: size_of::<XusbRequestNotification>() as u32, serial_no: serial, ..Default::default() };
            let ptr = (&mut req as *mut XusbRequestNotification).cast::<c_void>();
            let res = ioctl_overlapped_with_event(
                bus.0,
                &notify_event,
                IOCTL_XUSB_REQUEST_NOTIFICATION,
                &req,
                size_of::<XusbRequestNotification>() as u32,
                ptr,
                size_of::<XusbRequestNotification>() as u32,
            );
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if let Err(err) = res {
                // Another VigemTarget dropping calls CancelIoEx on the shared bus handle, which
                // cancels this pad's pending notification with ERROR_OPERATION_ABORTED (995).
                // Re-arm instead of killing rumble on surviving controllers.
                if err.code() == windows::Win32::Foundation::ERROR_OPERATION_ABORTED.to_hresult() {
                    continue;
                }
                break;
            }
            let now = (req.large_motor, req.small_motor);
            if now != last {
                last = now;
                sink(pad, now.0, now.1);
            }
        }
        if last != (0, 0) {
            sink(pad, 0, 0);
        }
    }

    fn submit(&mut self, report: XusbReport) -> windows::core::Result<()> {
        let req = XusbSubmitReport { size: size_of::<XusbSubmitReport>() as u32, serial_no: self.serial, report };
        ioctl_overlapped_with_event(self.bus.0, &self.submit_event, IOCTL_XUSB_SUBMIT_REPORT, &req, size_of::<XusbSubmitReport>() as u32, std::ptr::null_mut(), 0).map(drop)
    }
}

impl Drop for VigemTarget {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let req = VigemSerialRequest { size: size_of::<VigemSerialRequest>() as u32, serial_no: self.serial };
        let _ = ioctl_overlapped_with_event(self.bus.0, &self.submit_event, IOCTL_VIGEM_UNPLUG_TARGET, &req, size_of::<VigemSerialRequest>() as u32, std::ptr::null_mut(), 0);
        // SAFETY: cancel any pending overlapped notification IOCTL before joining.
        let _ = unsafe { CancelIoEx(self.bus.0, None) };
        if let Some(t) = self.notify_thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    None,
    Vigem,
    InputInjector,
}

fn detect_backend() -> Backend {
    static BACKEND: std::sync::OnceLock<Backend> = std::sync::OnceLock::new();
    *BACKEND.get_or_init(|| {
        if !find_vigem_paths().is_empty() {
            match VigemBusHandle::open() {
                Ok(_) => {
                    tracing::info!("ViGEmBus available: virtual Xbox 360 game controllers + rumble enabled");
                    return Backend::Vigem;
                }
                Err(e) => tracing::warn!("ViGEmBus device found but couldn't be opened ({e})"),
            }
        }
        if std::env::var("REMOTEMAN_GAMEPAD").as_deref() == Ok("1") && InjectorPad::start().is_ok() {
            tracing::info!("using Windows InputInjector for game controllers (pad 0 only, no rumble)");
            return Backend::InputInjector;
        }
        tracing::info!("ViGEmBus not installed (`winget install ViGEm.ViGEmBus`); `gamepad` is not offered");
        Backend::None
    })
}

/// Whether a working virtual controller backend (ViGEmBus or opt-in `InputInjector`) is available.
pub fn available() -> bool {
    detect_backend() != Backend::None
}

// ---- Fallback Windows InputInjector (pad 0 only, opt-in via REMOTEMAN_GAMEPAD=1) ----

fn buttons(mask: u16) -> GamepadButtons {
    const MAP: [(u16, GamepadButtons); 14] = [
        (0x0001, GamepadButtons::DPadUp),
        (0x0002, GamepadButtons::DPadDown),
        (0x0004, GamepadButtons::DPadLeft),
        (0x0008, GamepadButtons::DPadRight),
        (0x0010, GamepadButtons::Menu),
        (0x0020, GamepadButtons::View),
        (0x0040, GamepadButtons::LeftThumbstick),
        (0x0080, GamepadButtons::RightThumbstick),
        (0x0100, GamepadButtons::LeftShoulder),
        (0x0200, GamepadButtons::RightShoulder),
        (0x1000, GamepadButtons::A),
        (0x2000, GamepadButtons::B),
        (0x4000, GamepadButtons::X),
        (0x8000, GamepadButtons::Y),
    ];
    let mut out = GamepadButtons::None;
    for (bit, b) in MAP {
        if mask & bit != 0 {
            out |= b;
        }
    }
    out
}

struct InjectorPad(InputInjector);

// SAFETY: InputInjector is a free-threaded (MTA, agile) Windows runtime class; the session's
// handler thread makes it and uses it, and nothing else holds it.
unsafe impl Send for InjectorPad {}

impl InjectorPad {
    fn start() -> windows::core::Result<Self> {
        // SAFETY: plain call.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let injector = InputInjector::TryCreate()?;
        injector.InitializeGamepadInjection()?;
        Ok(Self(injector))
    }

    fn inject(&self, buttons_: u16, lt: f32, rt: f32, lx: f32, ly: f32, rx: f32, ry: f32) -> windows::core::Result<()> {
        let info = InjectedInputGamepadInfo::new()?;
        info.SetButtons(buttons(buttons_))?;
        info.SetLeftTrigger(lt.clamp(0.0, 1.0) as f64)?;
        info.SetRightTrigger(rt.clamp(0.0, 1.0) as f64)?;
        info.SetLeftThumbstickX(lx.clamp(-1.0, 1.0) as f64)?;
        info.SetLeftThumbstickY(ly.clamp(-1.0, 1.0) as f64)?;
        info.SetRightThumbstickX(rx.clamp(-1.0, 1.0) as f64)?;
        info.SetRightThumbstickY(ry.clamp(-1.0, 1.0) as f64)?;
        self.0.InjectGamepadInput(&info)
    }
}

impl Drop for InjectorPad {
    fn drop(&mut self) {
        let _ = self.0.UninitializeGamepadInjection();
    }
}

/// What the device's controllers do here, for one session.
#[derive(Default)]
pub struct Gamepad {
    bus: Option<Arc<VigemBusHandle>>,
    targets: [Option<VigemTarget>; MAX_PADS],
    injector: Option<InjectorPad>,
    rumble: Option<RumbleSink>,
    said_extra: bool,
    said_failed: bool,
}

impl Gamepad {
    pub fn with_rumble(rumble: Option<RumbleSink>) -> Self {
        Self { rumble, ..Default::default() }
    }

    /// A state from the device (an `Event::Gamepad`; any other event is ignored).
    pub fn inject(&mut self, event: &Event) {
        let Event::Gamepad { pad, flags, buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } = *event else { return };
        let backend = detect_backend();
        if backend == Backend::InputInjector {
            if pad != 0 {
                if !self.said_extra {
                    self.said_extra = true;
                    tracing::info!(pad, "InputInjector takes one injected game controller: only pad 0 is passed on. Said once.");
                }
                return;
            }
            if flags & 1 == 0 {
                self.injector = None;
                return;
            }
            if self.injector.is_none() {
                match InjectorPad::start() {
                    Ok(p) => self.injector = Some(p),
                    Err(e) => {
                        if !self.said_failed {
                            self.said_failed = true;
                            tracing::warn!("game controller injection can't start ({e}). Said once.");
                        }
                        return;
                    }
                }
            }
            if let Some(p) = &self.injector
                && let Err(e) = p.inject(buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y)
                && !self.said_failed
            {
                self.said_failed = true;
                tracing::warn!("Windows didn't take a game controller state ({e}). Said once.");
            }
            return;
        }
        if backend != Backend::Vigem {
            return;
        }
        let Some(slot) = self.targets.get_mut(pad as usize) else {
            return;
        };
        if flags & 1 == 0 {
            *slot = None;
            return;
        }
        if slot.is_none() {
            let bus = match &self.bus {
                Some(b) => b.clone(),
                None => match VigemBusHandle::open() {
                    Ok(b) => {
                        let b = Arc::new(b);
                        self.bus = Some(b.clone());
                        b
                    }
                    Err(e) => {
                        if !self.said_failed {
                            self.said_failed = true;
                            tracing::warn!("couldn't open ViGEmBus for game controllers ({e}). Said once.");
                        }
                        return;
                    }
                },
            };
            match VigemTarget::plug(bus, pad, self.rumble.clone()) {
                Ok(t) => *slot = Some(t),
                Err(e) => {
                    if !self.said_failed {
                        self.said_failed = true;
                        tracing::warn!("couldn't plug virtual Xbox 360 controller {pad} ({e}). Said once.");
                    }
                    return;
                }
            }
        }
        if let Some(target) = slot {
            let report = encode_xusb(buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y);
            if let Err(e) = target.submit(report)
                && !self.said_failed
            {
                self.said_failed = true;
                tracing::warn!("ViGEmBus didn't take controller {pad} state ({e}). Said once.");
            }
        }
    }

    /// The device leaves: every virtual controller is unplugged, with nothing held on it.
    pub fn release(&mut self) {
        for t in &mut self.targets {
            *t = None;
        }
        self.bus = None;
        self.injector = None;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use super::*;
    use windows::Win32::UI::Input::XboxController::{XINPUT_STATE, XINPUT_VIBRATION, XInputGetState, XInputSetState};

    fn xinput() -> Vec<(u32, XINPUT_STATE)> {
        (0..4u32)
            .filter_map(|i| {
                let mut s = XINPUT_STATE::default();
                // SAFETY: a slot number and a state to fill.
                (unsafe { XInputGetState(i, &mut s) } == 0).then_some((i, s))
            })
            .collect()
    }

    /// Plugs a real ViGEmBus Xbox 360 controller, presses A + Guide + DPadUp + sticks/triggers,
    /// verifies XInput sees it, triggers rumble via `XInputSetState`, verifies `RumbleSink` fires,
    /// and unplugs cleanly. Ignored by default (`-- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn a_virtual_controller_can_be_made_pressed_and_removed() {
        assert_eq!(detect_backend(), Backend::Vigem, "ViGEmBus must be installed to run this test");
        let before: std::collections::BTreeSet<u32> = xinput().into_iter().map(|(i, _)| i).collect();
        let got_rumble = Arc::new(Mutex::new(Vec::<(u8, u8, u8)>::new()));
        let r2 = got_rumble.clone();
        let mut gp = Gamepad::with_rumble(Some(Arc::new(move |pad, large, small| {
            println!("rumble callback: pad={pad} large={large} small={small}");
            r2.lock().unwrap().push((pad, large, small));
        })));
        gp.inject(&Event::Gamepad { pad: 0, flags: 1, buttons: 0, left_trigger: 0.0, right_trigger: 0.0, left_x: 0.0, left_y: 0.0, right_x: 0.0, right_y: 0.0 });

        let mut new_slot = None;
        for _ in 0..30 {
            for (i, _) in xinput() {
                if !before.contains(&i) {
                    new_slot = Some(i);
                }
            }
            if new_slot.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let slot = new_slot.expect("ViGEmBus virtual controller appeared in XInput");
        println!("virtual Xbox 360 controller enumerated at XInput slot {slot}");

        gp.inject(&Event::Gamepad {
            pad: 0,
            flags: 1,
            buttons: 0x1000 | 0x0400 | 0x0001, // A + Guide + DPadUp
            left_trigger: 0.5,
            right_trigger: 1.0,
            left_x: 0.5,
            left_y: -0.5,
            right_x: -1.0,
            right_y: 1.0,
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut s = XINPUT_STATE::default();
        assert_eq!(unsafe { XInputGetState(slot, &mut s) }, 0);
        println!("XInput state: buttons={:#06x} lt={} rt={} lx={} ly={}", s.Gamepad.wButtons.0, s.Gamepad.bLeftTrigger, s.Gamepad.bRightTrigger, s.Gamepad.sThumbLX, s.Gamepad.sThumbLY);
        // Standard `XInputGetState` masks out the Xbox Guide bit (`0x0400`); Guide preservation in
        // `XUSB_REPORT` is verified by `xusb_report_encoding_preserves_guide_and_clamps_axes`.
        assert_eq!(s.Gamepad.wButtons.0, 0x1001);
        assert_eq!(s.Gamepad.bRightTrigger, 255);
        assert_eq!(s.Gamepad.sThumbRX, -32768);
        assert_eq!(s.Gamepad.sThumbRY, 32767);

        let vib = XINPUT_VIBRATION { wLeftMotorSpeed: 40_000, wRightMotorSpeed: 20_000 };
        assert_eq!(unsafe { XInputSetState(slot, &vib) }, 0);
        for _ in 0..30 {
            if !got_rumble.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let rumbles = got_rumble.lock().unwrap().clone();
        assert!(!rumbles.is_empty(), "expected rumble notification from ViGEmBus");
        let (_, large, small) = rumbles.last().copied().unwrap();
        assert!(large > 100 && small > 50, "expected non-zero motor values, got large={large} small={small}");

        gp.release();
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_ne!(unsafe { XInputGetState(slot, &mut s) }, 0, "virtual pad must unplug cleanly on release");
    }

    #[test]
    fn xinput_buttons_map_to_windows_gaming_input() {
        assert_eq!(buttons(0x1000 | 0x0001 | 0x0400), GamepadButtons::A | GamepadButtons::DPadUp);
        assert_eq!(buttons(0), GamepadButtons::None);
        assert_eq!(buttons(0x0010 | 0x0020), GamepadButtons::Menu | GamepadButtons::View);
    }

    #[test]
    fn xusb_report_encoding_preserves_guide_and_clamps_axes() {
        let r = encode_xusb(0x1401, 0.5, 1.5, -1.5, 1.0, 0.0, -0.5);
        assert_eq!(r.buttons, 0x1401);
        assert_eq!(r.left_trigger, 128);
        assert_eq!(r.right_trigger, 255);
        assert_eq!(r.thumb_lx, -32768);
        assert_eq!(r.thumb_ly, 32767);
        assert_eq!(r.thumb_rx, 0);
        assert_eq!(r.thumb_ry, -16384);
    }
}
