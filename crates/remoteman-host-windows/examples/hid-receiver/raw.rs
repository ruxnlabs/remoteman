//! Foreground mouse only. No raw keyboard, background sink or report I/O.
use crate::relative::{Mouse, Trial};
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Owned, PCWSTR};

pub(super) fn register(window: Option<HWND>) -> windows::core::Result<()> {
    let mouse = RAWINPUTDEVICE {
        usUsagePage: HID_USAGE_PAGE_GENERIC,
        usUsage: HID_USAGE_GENERIC_MOUSE,
        dwFlags: if window.is_some() {
            RIDEV_DEVNOTIFY
        } else {
            RIDEV_REMOVE
        },
        hwndTarget: window.unwrap_or_default(),
    };
    // SAFETY: the target is our sole live window, or null on removal.
    unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) }
}

// RIDI_PREPARSEDDATA can be empty for RIM_TYPEMOUSE. Query only the
// collection metadata with access 0. Never retain or print the path.
fn report4_caps(device: HANDLE) -> Option<bool> {
    let mut name = [0u32; 256];
    let capacity = (size_of_val(&name) / size_of::<u16>() - 1) as u32;
    let mut chars = capacity;
    // SAFETY: DWORD-aligned storage for 512 UTF-16 units including a spare
    // terminator. The file and the HidD allocation are released here.
    unsafe {
        let copied = GetRawInputDeviceInfoW(
            Some(device),
            RIDI_DEVICENAME,
            Some(name.as_mut_ptr().cast()),
            &mut chars,
        );
        if !(1..=capacity).contains(&copied) {
            return None;
        }
        let file = Owned::new(
            CreateFileW(
                PCWSTR(name.as_ptr().cast()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
            .ok()?,
        );
        let mut data = PHIDP_PREPARSED_DATA::default();
        if !HidD_GetPreparsedData(*file, &mut data) {
            return None;
        }
        let result = matches_report4(data);
        HidD_FreePreparsedData(data);
        result
    }
}

// RAWMOUSE carries no report ID. Compare the collection with descriptor.h.
// Another device could expose the same descriptor.
unsafe fn matches_report4(data: PHIDP_PREPARSED_DATA) -> Option<bool> {
    let mut caps = HIDP_CAPS::default();
    // SAFETY: the caller keeps the preparsed data live for all HidP calls.
    // Each count is bounded by the associated output array.
    unsafe {
        if HidP_GetCaps(data, &mut caps) != HIDP_STATUS_SUCCESS {
            return None;
        }
        if caps.UsagePage != HID_USAGE_PAGE_GENERIC
            || caps.Usage != HID_USAGE_GENERIC_MOUSE
            || caps.NumberInputButtonCaps != 1
            || !(2..=3).contains(&caps.NumberInputValueCaps)
        {
            return Some(false);
        }
        let mut b = HIDP_BUTTON_CAPS::default();
        let mut count = 1;
        if HidP_GetButtonCaps(HidP_Input, &mut b, &mut count, data) != HIDP_STATUS_SUCCESS
            || count != 1
            || b.ReportID != 4
            || b.UsagePage != HID_USAGE_PAGE_BUTTON
            || !b.IsRange
            || b.Anonymous.Range.UsageMin != 1
            || b.Anonymous.Range.UsageMax != 5
        {
            return Some(false);
        }
        let relative = |usage, bits, max: i32| {
            let mut values = [HIDP_VALUE_CAPS::default(); 3];
            let mut n = values.len() as u16;
            HidP_GetSpecificValueCaps(
                HidP_Input,
                Some(HID_USAGE_PAGE_GENERIC),
                None,
                Some(usage),
                values.as_mut_ptr(),
                &mut n,
                data,
            ) == HIDP_STATUS_SUCCESS
                && n == 1
                && values[0].ReportID == 4
                && !values[0].IsAbsolute
                && values[0].BitSize == bits
                && values[0].LogicalMin == -max
                && values[0].LogicalMax == max
        };
        Some(
            relative(HID_USAGE_GENERIC_X, 16, 32767)
                && relative(HID_USAGE_GENERIC_Y, 16, 32767)
                && relative(HID_USAGE_GENERIC_WHEEL, 8, 127),
        )
    }
}

// Called only for a message dequeued for our focused window, before
// DispatchMessageW lets DefWindowProcW clean up the foreground packet.
pub(super) fn observe(trial: &mut Trial, msg: &MSG) -> Option<&'static str> {
    if msg.message == WM_INPUT_DEVICE_CHANGE
        && msg.wParam.0 == GIDC_REMOVAL as usize
        && trial.device_changed(msg.lParam.0 as usize)
    {
        return Some("device_removed");
    }
    if msg.message != WM_INPUT || msg.wParam.0 & 0xff != RIM_INPUT as usize {
        return None;
    }
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: fixed-size aligned storage. Only access the mouse union
    // after checking the returned size, header and foreground code.
    unsafe {
        let copied = GetRawInputData(
            HRAWINPUT(msg.lParam.0 as _),
            RID_INPUT,
            Some((&raw mut raw).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        );
        if copied as usize != size_of::<RAWINPUT>()
            || raw.header.dwSize != copied
            || raw.header.dwType != RIM_TYPEMOUSE.0
            || raw.header.wParam.0 & 0xff != RIM_INPUT as usize
        {
            return Some("raw_input");
        }
        let device = raw.header.hDevice;
        let id = if device.is_invalid() {
            0
        } else {
            device.0 as usize
        };
        let m = raw.data.mouse;
        if m.usFlags.0 & MOUSE_ATTRIBUTES_CHANGED.0 != 0 && trial.device_changed(id) {
            return Some("device_changed");
        }
        let buttons = m.Anonymous.Anonymous;
        trial.record(
            id,
            || report4_caps(device),
            Mouse {
                absolute: m.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 != 0,
                x: m.lLastX,
                y: m.lLastY,
                buttons: buttons.usButtonFlags,
                wheel: if buttons.usButtonFlags & RI_MOUSE_WHEEL as u16 != 0 {
                    buttons.usButtonData as i16
                } else {
                    0
                },
            },
        );
    }
    trial.failure()
}
