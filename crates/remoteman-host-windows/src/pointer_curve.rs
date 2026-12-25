//! Reads Windows' native relative pointer transfer settings (`SPI_GETMOUSESPEED`,
//! `SPI_GETMOUSE`, and `HKCU\Control Panel\Mouse\SmoothMouse{X,Y}Curve`) so a viewer can
//! simulate relative pointer acceleration deterministically instead of guessing from delayed
//! integer samples.

/// Decode five 8-byte little-endian 16.16 fixed-point entries (Windows' `SmoothMouse{X,Y}Curve`
/// binary registry layout: 40 bytes = 5 × `(u32 fixed16_16, u32 pad)`).
pub fn parse_smooth_curve(bytes: &[u8]) -> Option<[f32; 5]> {
    if bytes.len() < 40 {
        return None;
    }
    let mut out = [0.0f32; 5];
    for i in 0..5 {
        let off = i * 8;
        let raw = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        let val = raw as f32 / 65536.0;
        if !val.is_finite() || (i > 0 && val < out[i - 1]) {
            return None;
        }
        out[i] = val;
    }
    Some(out)
}

#[cfg(windows)]
pub fn read(dpi: u32, refresh: u32) -> remoteman_core::Message {
    use core::ffi::c_void;
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETMOUSE, SPI_GETMOUSESPEED, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };

    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as isize;
    const HKEY_USERS: isize = 0x8000_0003u32 as isize;
    const RRF_RT_REG_BINARY: u32 = 0x0000_0008;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            hkey: isize,
            lp_sub_key: *const u16,
            lp_value: *const u16,
            dw_flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut c_void,
            pcb_data: *mut u32,
        ) -> i32;
    }

    fn read_reg_curve(root: isize, subkey_str: &str, name: &str) -> Option<[f32; 5]> {
        let subkey: Vec<u16> = subkey_str.encode_utf16().chain(std::iter::once(0)).collect();
        let value: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut buf = [0u8; 64];
        let mut len = buf.len() as u32;
        let status = unsafe {
            RegGetValueW(
                root,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_BINARY,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if status != 0 {
            return None;
        }
        parse_smooth_curve(&buf[..len as usize])
    }

    // Read pointer settings from the interactive input desktop rather than SYSTEM's default.
    let _ = crate::desk::follow();

    let mut speed_raw: u32 = 10;
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSESPEED,
            0,
            Some((&mut speed_raw as *mut u32).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    let speed = speed_raw.clamp(1, 20) as u8;

    let mut params = [0i32; 3];
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSE,
            0,
            Some(params.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };

    let (smooth_x, smooth_y) = if params[2] > 0 {
        let (root, subkey) = if crate::desk::is_system() {
            if let Some(sid) = crate::desk::console_user_sid() {
                (HKEY_USERS, format!("{sid}\\Control Panel\\Mouse"))
            } else {
                (HKEY_CURRENT_USER, "Control Panel\\Mouse".to_string())
            }
        } else {
            (HKEY_CURRENT_USER, "Control Panel\\Mouse".to_string())
        };
        match (
            read_reg_curve(root, &subkey, "SmoothMouseXCurve"),
            read_reg_curve(root, &subkey, "SmoothMouseYCurve"),
        ) {
            (Some(x), Some(y)) => (Some(x), Some(y)),
            _ => (None, None),
        }
    } else {
        (None, None)
    };

    let dpi = dpi.max(96);
    let refresh = refresh.max(30);
    tracing::info!(
        speed,
        threshold1 = params[0],
        threshold2 = params[1],
        accel = params[2],
        dpi,
        refresh,
        smooth = smooth_x.is_some(),
        "pointer curve"
    );

    remoteman_core::Message::PointerCurve {
        speed,
        threshold1: params[0],
        threshold2: params[1],
        accel: params[2],
        dpi,
        refresh,
        smooth_x,
        smooth_y,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_smooth_curve;

    #[test]
    fn parses_standard_windows_16_16_fixed_point_curve() {
        let vals: [u32; 5] = [0x0000_0000, 0x0000_199A, 0x0000_6666, 0x0000_C000, 0x0002_0000];
        let mut bytes = Vec::with_capacity(40);
        for v in vals {
            bytes.extend_from_slice(&v.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
        }
        let parsed = parse_smooth_curve(&bytes).expect("valid 40-byte curve");
        assert_eq!(parsed[0], 0.0);
        assert!((parsed[1] - 0.1).abs() < 0.001);
        assert!((parsed[2] - 0.4).abs() < 0.001);
        assert!((parsed[3] - 0.75).abs() < 0.001);
        assert!((parsed[4] - 2.0).abs() < 0.0001);
    }

    #[test]
    fn rejects_short_or_non_monotonic_curves() {
        assert!(parse_smooth_curve(&[0u8; 39]).is_none());
        let mut bad = [0u8; 40];
        bad[8..12].copy_from_slice(&0x0002_0000u32.to_le_bytes());
        bad[16..20].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        assert!(parse_smooth_curve(&bad).is_none());
    }
}
