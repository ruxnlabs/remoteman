//! AMD Advanced Media Framework (AMF) hardware encoder via `shim/amf_shim.c`:
//! 8-bit (`NV12`) or 10-bit (`P010`), HEVC or AV1, SDR BT.709 or HDR10 BT.2020 PQ,
//! fed from Direct3D 11 textures on Windows.

use std::ffi::{CStr, c_char, c_int, c_void};

use anyhow::{Result, bail};

use crate::{Codec, FrameEncoder, HdrLight, How, Made, RATE_BUFFER_FPS, rate_buffer_divisor};
#[cfg(windows)]
use crate::text;

/// Configuration for opening an AMD AMF encoder on a Direct3D 11 device.
#[derive(Debug, Clone)]
pub struct AmfConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    /// 8 (`NV12` SDR) or 10 (`P010` SDR/HDR10). Forced to 10 when `hdr` is true.
    pub depth: u8,
    pub hdr: bool,
    pub light: Option<HdrLight>,
    /// Requested long-term reference frame slots (capped to 4 and hardware limits).
    pub long_term: u32,
    pub gaming: bool,
}

#[repr(C)]
struct AmfCfg {
    codec: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    depth: u32,
    hdr_pq: u32,
    long_term: u32,
    hdr_light: u32,
    hdr_chroma: [u32; 8],
    hdr_max_lum: u32,
    hdr_min_lum: u32,
    hdr_max_cll: u32,
    hdr_max_fall: u32,
    rate_buffer_div: u32,
    gaming: u32,
}

unsafe extern "C" {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn rm_amf_open_d3d11(device: *mut c_void, cfg: *const AmfCfg, err: *mut c_char, errlen: c_int) -> *mut c_void;
    #[cfg_attr(not(windows), allow(dead_code))]
    fn rm_amf_register_d3d11(e: *mut c_void, texture: *mut c_void) -> c_int;
    fn rm_amf_encode(
        e: *mut c_void,
        idx: c_int,
        ts: u64,
        force_idr: c_int,
        mark: c_int,
        refer: u32,
        data: *mut *const u8,
        size: *mut u32,
        key: *mut c_int,
        long_term: *mut u32,
    ) -> c_int;
    fn rm_amf_set_bitrate(e: *mut c_void, bitrate: u32) -> c_int;
    fn rm_amf_invalidate(e: *mut c_void, ts: u64) -> c_int;
    fn rm_amf_short_term(e: *mut c_void) -> u32;
    fn rm_amf_long_term(e: *mut c_void) -> u32;
    fn rm_amf_depth(e: *mut c_void) -> u32;
    fn rm_amf_error(e: *mut c_void) -> *const c_char;
    fn rm_amf_close(e: *mut c_void);
    #[cfg(test)]
    fn rm_amf_cfg_size() -> u32;
    #[cfg(test)]
    fn rm_amf_resolve_depth(depth: u32, hdr_pq: u32) -> u32;
    #[cfg(test)]
    fn rm_amf_calc_vbv_size(bitrate: u32, fps: u32, rate_buffer_div: u32) -> u32;
}

impl AmfConfig {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn raw(&self) -> AmfCfg {
        let mut raw = AmfCfg {
            codec: (self.codec == Codec::Av1) as u32,
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate: self.bitrate,
            depth: if self.depth == 8 && !self.hdr { 8 } else { 10 },
            hdr_pq: self.hdr as u32,
            long_term: self.long_term,
            hdr_light: 0,
            hdr_chroma: [0; 8],
            hdr_max_lum: 0,
            hdr_min_lum: 0,
            hdr_max_cll: 0,
            hdr_max_fall: 0,
            rate_buffer_div: rate_buffer_divisor(self.fps, RATE_BUFFER_FPS.load(std::sync::atomic::Ordering::Relaxed)),
            gaming: self.gaming as u32,
        };
        if let (true, Some(l)) = (self.hdr, self.light) {
            raw.hdr_light = 1;
            raw.hdr_chroma = HdrLight::BT2020;
            raw.hdr_max_lum = (l.peak * 10000.0).round().clamp(1.0, u32::MAX as f32) as u32;
            raw.hdr_min_lum = (l.min * 10000.0).round().max(0.0) as u32;
            raw.hdr_max_cll = l.max_cll;
            raw.hdr_max_fall = l.max_fall;
        }
        raw
    }
}

/// An open AMD AMF encoder session.
pub struct AmfEncoder {
    enc: *mut c_void,
    pub note: String,
}

impl AmfEncoder {
    /// Open an AMD AMF encoder session on a Direct3D 11 device.
    ///
    /// # Safety
    /// `device` must be a live `ID3D11Device*` with multithread protection enabled, and must
    /// outlive the returned encoder.
    #[cfg(windows)]
    pub unsafe fn new_d3d11(device: *mut c_void, cfg: &AmfConfig) -> Result<Self> {
        let mut err = [0 as c_char; 256];
        let raw = cfg.raw();
        // SAFETY: `device` is guaranteed live by the caller; `err` is writable for 256 bytes.
        unsafe {
            let enc = rm_amf_open_d3d11(device, &raw, err.as_mut_ptr(), 256);
            if enc.is_null() {
                bail!("{}", text(&err));
            }
            Ok(Self { enc, note: text(&err) })
        }
    }

    /// Register a Direct3D 11 texture (`NV12` for 8-bit, `P010` for 10-bit) as an encoder input.
    ///
    /// # Safety
    /// `texture` must be a live `ID3D11Texture2D*` belonging to the device passed to
    /// [`Self::new_d3d11`], and must outlive the encoder.
    #[cfg(windows)]
    pub unsafe fn add_texture(&mut self, texture: *mut c_void) -> Result<usize> {
        // SAFETY: `self.enc` is live and the caller guarantees `texture` outlives it.
        let idx = unsafe { rm_amf_register_d3d11(self.enc, texture) };
        if idx < 0 {
            bail!("{}", self.last_error());
        }
        Ok(idx as usize)
    }

    fn last_error(&self) -> String {
        // SAFETY: `self.enc` is live and returns its own NUL-terminated buffer.
        unsafe { CStr::from_ptr(rm_amf_error(self.enc)) }.to_string_lossy().into_owned()
    }

    pub fn depth(&self) -> u32 {
        // SAFETY: `self.enc` is live.
        unsafe { rm_amf_depth(self.enc) }
    }
}

impl FrameEncoder for AmfEncoder {
    fn note(&self) -> &str {
        &self.note
    }

    fn short_term(&self) -> u32 {
        // SAFETY: `self.enc` is live.
        unsafe { rm_amf_short_term(self.enc) }
    }

    fn long_term(&self) -> u32 {
        // SAFETY: `self.enc` is live.
        unsafe { rm_amf_long_term(self.enc) }
    }

    fn encode_how(&mut self, idx: usize, timestamp: u64, how: How) -> Result<Made<'_>> {
        let (mut data, mut size, mut key, mut long_term) = (std::ptr::null(), 0u32, 0, 0u32);
        let mark = how.mark.map_or(-1, |m| m as c_int);
        // SAFETY: returned slice points into `self.enc`'s buffer valid until the next `&mut self` call.
        unsafe {
            if rm_amf_encode(self.enc, idx as c_int, timestamp, how.idr as c_int, mark, how.refer, &mut data, &mut size, &mut key, &mut long_term) != 0 {
                bail!("{}", self.last_error());
            }
            Ok(Made {
                data: std::slice::from_raw_parts(data, size as usize),
                key: key != 0,
                marked: (long_term >> 31 != 0).then_some(long_term >> 16 & 0xff),
                referred: long_term & 0xffff,
                qp: 0,
            })
        }
    }

    fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        // SAFETY: `self.enc` is live.
        if unsafe { rm_amf_set_bitrate(self.enc, bitrate) } != 0 {
            bail!("{}", self.last_error());
        }
        Ok(())
    }

    fn invalidate(&mut self, timestamp: u64) -> Result<()> {
        // SAFETY: `self.enc` is live.
        if unsafe { rm_amf_invalidate(self.enc, timestamp) } != 0 {
            bail!("{}", self.last_error());
        }
        Ok(())
    }
}

impl Drop for AmfEncoder {
    fn drop(&mut self) {
        // SAFETY: owned pointer released once.
        unsafe { rm_amf_close(self.enc) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amf_cfg_abi_matches_c_shim() {
        assert_eq!(std::mem::size_of::<AmfCfg>() as u32, unsafe { rm_amf_cfg_size() });
    }

    #[test]
    fn amf_depth_resolution() {
        assert_eq!(unsafe { rm_amf_resolve_depth(8, 0) }, 8);
        assert_eq!(unsafe { rm_amf_resolve_depth(10, 0) }, 10);
        // HDR always forces 10-bit even if depth=8 was requested.
        assert_eq!(unsafe { rm_amf_resolve_depth(8, 1) }, 10);
        assert_eq!(unsafe { rm_amf_resolve_depth(10, 1) }, 10);
    }

    #[test]
    fn amf_vbv_calculation() {
        assert_eq!(unsafe { rm_amf_calc_vbv_size(60_000_000, 60, 0) }, 1_000_000);
        assert_eq!(unsafe { rm_amf_calc_vbv_size(60_000_000, 120, 60) }, 1_000_000);
        assert_eq!(unsafe { rm_amf_calc_vbv_size(60_000_000, 120, 120) }, 500_000);
        // Floor prevents tiny buffers at very low bitrates.
        assert_eq!(unsafe { rm_amf_calc_vbv_size(1_000_000, 60, 0) }, 65_536);
    }
}
