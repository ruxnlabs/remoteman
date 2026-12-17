//! NVENC through NVIDIA's API directly (by way of the C wrapper in `shim/`): 10-bit, 4:2:0 or
//! 4:4:4, HEVC or AV1, tuned for the lowest delay. On Linux it is fed from CUDA memory that
//! Vulkan wrote; on Windows from P010 textures of a Direct3D 11 device (4:2:0 only).
//!
//! What a host needs of any encoder is the small [`FrameEncoder`] trait, and what it does with
//! a client's loss reports is [`recovery::Recovery`]; neither knows about NVIDIA, so another
//! encoder (AMF, QSV, Direct3D 12 Video Encode, VA-API) goes behind the same two.

pub mod recovery;

use std::ffi::{CStr, c_char, c_int, c_void};

use anyhow::{Result, bail};

#[cfg(target_os = "linux")]
pub mod vaapi;

/// NVENC's rate buffer holds a second's bits divided by this when the picture's rate is higher
/// (0: one frame's worth, whatever the rate). Read when an encoder is opened. 0 here, so the Linux
/// host keeps one frame's worth; the Windows host sets 60 at its start (`--rate-buffer-fps`).
pub static RATE_BUFFER_FPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// What NVENC's rate buffer is the bitrate divided by: one frame's worth at `fps` (60 when it is
/// unknown), or `rate_buffer_fps` frames' worth a second when that is lower than `fps`.
pub fn rate_buffer_divisor(fps: u32, rate_buffer_fps: u32) -> u32 {
    let per_frame = if fps == 0 { 60 } else { fps };
    if rate_buffer_fps > 0 && rate_buffer_fps < per_frame { rate_buffer_fps } else { per_frame }
}

/// The constant quantiser NVENC is given for a refining frame. `qp` is on the H.264 and HEVC
/// scale (1 to 51); AV1's runs 0 to 255, so for AV1 it is scaled to that range, and the same
/// `qp` asks for about the same fineness whichever codec the session has.
pub fn nvenc_const_qp(codec: Codec, qp: u32) -> u32 {
    if qp == 0 {
        return 0;
    }
    match codec {
        Codec::Av1 => (qp.min(51) * 255).div_ceil(51),
        _ => qp.min(51),
    }
}

#[repr(C)]
struct Cfg {
    codec: u32,
    chroma444: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    preset: u32,
    hdr_pq: u32,
    long_term: u32,
    short_term: u32,
    hdr_light: u32,
    hdr_chroma: [u32; 8],
    hdr_max_lum: u32,
    hdr_min_lum: u32,
    hdr_max_cll: u32,
    hdr_max_fall: u32,
    slices: u32,
    rate_buffer_div: u32,
    split: u32,
}

/// What an HDR stream (BT.2020 PQ) says about the picture's light, as the mastering display
/// colour volume (SMPTE ST 2086) and the content light level (CTA-861.3), written on keyframes:
/// SEI messages in HEVC, metadata OBUs in AV1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrLight {
    /// The display's peak luminance, in nits.
    pub peak: f32,
    /// Its black level, in nits.
    pub min: f32,
    /// MaxCLL: the brightest pixel's light, in nits (0: unknown).
    pub max_cll: u32,
    /// MaxFALL: the brightest frame's average light, in nits (0: unknown).
    pub max_fall: u32,
}

impl HdrLight {
    /// BT.2020 primaries and a D65 white point, in ST 2086's units of 0.00002: green, blue, red,
    /// white, each x then y.
    const BT2020: [u32; 8] = [8500, 39850, 6550, 2300, 35400, 14600, 15635, 16450];
}

#[cfg(not(windows))]
unsafe extern "C" {
    fn rm_cuda_open(err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_cuda_close(c: *mut c_void);
    fn rm_cuda_import(c: *mut c_void, fd: c_int, size: u64, devptr: *mut u64, err: *mut c_char, errlen: c_int) -> c_int;
    fn rm_nvenc_open(cuda: *mut c_void, cfg: *const Cfg, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_nvenc_register(e: *mut c_void, devptr: u64, pitch: u32) -> c_int;
}

#[cfg(windows)]
unsafe extern "C" {
    fn rm_nvenc_open_d3d11(device: *mut c_void, cfg: *const Cfg, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_nvenc_register_d3d11(e: *mut c_void, texture: *mut c_void) -> c_int;
}

unsafe extern "C" {
    fn rm_nvenc_error(e: *mut c_void) -> *const c_char;
    #[allow(clippy::too_many_arguments)]
    fn rm_nvenc_encode(e: *mut c_void, idx: c_int, ts: u64, force_idr: c_int, first: c_int, mark: c_int, refer: u32, data: *mut *const u8, size: *mut u32, key: *mut c_int, long_term: *mut u32) -> c_int;
    fn rm_nvenc_short_term(e: *mut c_void) -> u32;
    fn rm_nvenc_last_qp(e: *mut c_void) -> u32;
    fn rm_nvenc_long_term(e: *mut c_void) -> u32;
    fn rm_nvenc_engines(e: *mut c_void) -> u32;
    fn rm_nvenc_split(e: *mut c_void) -> u32;
    fn rm_nvenc_set_bitrate(e: *mut c_void, bitrate: u32) -> c_int;
    fn rm_nvenc_invalidate(e: *mut c_void, ts: u64) -> c_int;
    fn rm_nvenc_boost_begin(e: *mut c_void, factor: u32, qp: u32) -> c_int;
    fn rm_nvenc_boost_end(e: *mut c_void) -> c_int;
    fn rm_nvenc_close(e: *mut c_void);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Hevc,
    Av1,
}

pub struct Config {
    pub codec: Codec,
    pub chroma444: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub preset: u32,
    /// How many long-term reference frames to keep room for: frames the encoder holds on to
    /// when told, to build a later frame from when everything recent was lost on the way.
    pub long_term: u32,
    /// How many recent frames the encoder keeps to refer to. `None`: the usual four, and for
    /// large HEVC pictures three, so the stream's level stays where decoders expect it. Said
    /// outright, both numbers are taken as they are.
    pub short_term: Option<u32>,
    /// HEVC: cut each picture into this many slices (0: one), so a software decoder can use threads.
    pub slices: u32,
    /// Split encoding: the picture cut into strips, each encoded by one of the card's encoder
    /// engines at the same time, so a picture takes less time. 0: as the driver likes (large
    /// pictures only, and two strips); 1: never; 2 to 4: that many, or as many as the card has
    /// engines where it has fewer (one engine: no strips).
    pub split: u32,
}

/// How to encode one frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct How {
    /// As a keyframe.
    pub idr: bool,
    /// Keep it as long-term frame number this.
    pub mark: Option<u32>,
    /// Build it from these long-term frames only (bit i: frame i), not from recent ones.
    pub refer: u32,
    /// The stream's first frame: the client has no picture of it yet and no frame waits behind
    /// it, so its keyframe may take a few frames' worth of bits and come out sharp. A keyframe
    /// later in the stream (asked for after a loss, or by a decoder starting over) keeps to a
    /// frame's worth, since the frames after it would queue behind a big one. An encoder that
    /// has no such room leaves it be.
    pub first: bool,
}

/// One encoded frame.
pub struct Made<'a> {
    pub data: &'a [u8],
    pub key: bool,
    /// The long-term frame number the encoder kept it as, if it did.
    pub marked: Option<u32>,
    /// The long-term frames it was built from (bit i: frame i).
    pub referred: u32,
    /// The frame's average quantiser as the encoder reports it (lower is finer; HEVC's scale
    /// runs to 51, AV1's to 255), or 0 where the encoder doesn't say (Media Foundation's,
    /// VA-API's) or says something off its codec's scale. For logs: it shows whether the encoder
    /// is spending its rate.
    pub qp: u32,
}

/// What a host asks of an encoder, whichever it is. Inputs are registered with the encoder in
/// its own way (CUDA memory, Direct3D textures) and named here by their index.
pub trait FrameEncoder {
    /// What the encoder said about itself when it opened, for the log.
    fn note(&self) -> &str;
    /// How many recent frames it keeps to refer to.
    fn short_term(&self) -> u32;
    /// How many long-term frames it agreed to keep.
    fn long_term(&self) -> u32;
    /// Encode input `idx` as `how` says; `timestamp` is the frame's number, by which
    /// [`Self::invalidate`] names it later.
    fn encode_how(&mut self, idx: usize, timestamp: u64, how: How) -> Result<Made<'_>>;
    /// Encode at this many bits a second from the next frame on, with no keyframe.
    fn set_bitrate(&mut self, bitrate: u32) -> Result<()>;
    /// Whether [`Self::encode_refined`] does anything (NVENC only).
    fn can_refine(&self) -> bool {
        false
    }
    /// Like [`Self::encode_how`], with room for `factor` times the bits the rate allows one
    /// frame, and the rate back as it was straight after. For static refinement. With `qp` not
    /// 0, the frame is made at that constant quantiser instead (`factor` is the fallback).
    fn encode_refined(&mut self, _idx: usize, _timestamp: u64, _how: How, _factor: u32, _qp: u32) -> Result<Made<'_>> {
        bail!("this encoder cannot refine a still picture")
    }
    /// The frame with this timestamp was lost on the way: stop referring to it.
    fn invalidate(&mut self, timestamp: u64) -> Result<()>;
}

pub struct Encoder {
    #[cfg_attr(windows, allow(dead_code))]
    cuda: *mut c_void,
    enc: *mut c_void,
    /// The stream's codec: a refining frame's quantiser is on its scale.
    codec: Codec,
    /// What the encoder said about itself when it opened.
    pub note: String,
}

fn text(buf: &[c_char]) -> String {
    // SAFETY: the wrapper always terminates what it writes, and the buffer starts zeroed.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

impl Config {
    fn raw(&self) -> Cfg {
        Cfg {
            codec: (self.codec == Codec::Av1) as u32,
            chroma444: self.chroma444 as u32,
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate: self.bitrate,
            preset: self.preset,
            hdr_pq: 0,
            long_term: self.long_term,
            short_term: self.short_term.unwrap_or(0),
            hdr_light: 0,
            hdr_chroma: [0; 8],
            hdr_max_lum: 0,
            hdr_min_lum: 0,
            hdr_max_cll: 0,
            hdr_max_fall: 0,
            slices: self.slices,
            rate_buffer_div: rate_buffer_divisor(self.fps, RATE_BUFFER_FPS.load(std::sync::atomic::Ordering::Relaxed)),
            split: self.split,
        }
    }
}

impl Encoder {
    /// An encoder fed from CUDA memory (see [`Self::add_input`]).
    #[cfg(not(windows))]
    pub fn new(cfg: &Config) -> Result<Self> {
        let mut err = [0 as c_char; 256];
        // SAFETY: the wrapper's contract; `err` is a writable buffer of the given length.
        unsafe {
            let cuda = rm_cuda_open(err.as_mut_ptr(), 256);
            if cuda.is_null() {
                bail!("{}", text(&err));
            }
            let enc = rm_nvenc_open(cuda, &cfg.raw(), err.as_mut_ptr(), 256);
            if enc.is_null() {
                rm_cuda_close(cuda);
                bail!("{}", text(&err));
            }
            Ok(Self { cuda, enc, codec: cfg.codec, note: text(&err) })
        }
    }

    /// An encoder fed from textures of a Direct3D 11 device (see [`Self::add_texture`]).
    /// `hdr`: the stream says BT.2020 primaries, PQ and the BT.2020 matrix rather than BT.709.
    /// For 4:4:4 the texture is 10-bit R'G'B' that NVENC converts (see [`Self::add_texture`]).
    ///
    /// # Safety
    /// `device` must be a live `ID3D11Device*` with multithread protection switched on (the
    /// encoder works on it from threads of its own), and must outlive the encoder.
    #[cfg(windows)]
    pub unsafe fn new_d3d11(device: *mut c_void, cfg: &Config, hdr: bool) -> Result<Self> {
        // SAFETY: as the caller vouches.
        unsafe { Self::new_d3d11_light(device, cfg, hdr, None) }
    }

    /// As [`Self::new_d3d11`], and an HDR stream (`hdr`) with `light` says it in its keyframes:
    /// BT.2020 mastering primaries, the display's peak and black, MaxCLL and MaxFALL.
    ///
    /// # Safety
    /// As [`Self::new_d3d11`].
    #[cfg(windows)]
    pub unsafe fn new_d3d11_light(device: *mut c_void, cfg: &Config, hdr: bool, light: Option<HdrLight>) -> Result<Self> {
        let mut err = [0 as c_char; 256];
        let mut raw = cfg.raw();
        raw.hdr_pq = hdr as u32;
        if let (true, Some(l)) = (hdr, light) {
            raw.hdr_light = 1;
            raw.hdr_chroma = HdrLight::BT2020;
            raw.hdr_max_lum = (l.peak * 10000.0).round().clamp(1.0, u32::MAX as f32) as u32;
            raw.hdr_min_lum = (l.min * 10000.0).round().max(0.0) as u32;
            raw.hdr_max_cll = l.max_cll;
            raw.hdr_max_fall = l.max_fall;
        }
        // SAFETY: the wrapper's contract; `err` is a writable buffer of the given length.
        unsafe {
            let enc = rm_nvenc_open_d3d11(device, &raw, err.as_mut_ptr(), 256);
            if enc.is_null() {
                bail!("{}", text(&err));
            }
            Ok(Self { cuda: std::ptr::null_mut(), enc, codec: cfg.codec, note: text(&err) })
        }
    }

    /// Register a texture of the encoder's size as an input: P010 for 4:2:0, R10G10B10A2 of
    /// BT.709 R'G'B' for 4:4:4. Returns the input's index.
    ///
    /// # Safety
    /// `texture` must be a live `ID3D11Texture2D*` of the device the encoder was opened on, and
    /// must outlive the encoder.
    #[cfg(windows)]
    pub unsafe fn add_texture(&mut self, texture: *mut c_void) -> Result<usize> {
        // SAFETY: a live encoder; the caller vouches for the texture.
        let idx = unsafe { rm_nvenc_register_d3d11(self.enc, texture) };
        if idx < 0 {
            bail!("{}", self.last_error());
        }
        Ok(idx as usize)
    }

    fn last_error(&self) -> String {
        // SAFETY: a live encoder; the string is its own buffer.
        unsafe { CStr::from_ptr(rm_nvenc_error(self.enc)) }.to_string_lossy().into_owned()
    }

    /// Share memory Vulkan exported (CUDA takes `fd` over) and register it as an input.
    /// Returns the input's index.
    #[cfg(not(windows))]
    pub fn add_input(&mut self, fd: i32, size: u64, pitch: u32) -> Result<usize> {
        let mut err = [0 as c_char; 256];
        let mut ptr = 0u64;
        // SAFETY: as above.
        unsafe {
            if rm_cuda_import(self.cuda, fd, size, &mut ptr, err.as_mut_ptr(), 256) != 0 {
                bail!("{}", text(&err));
            }
            let idx = rm_nvenc_register(self.enc, ptr, pitch);
            if idx < 0 {
                bail!("{}", self.last_error());
            }
            Ok(idx as usize)
        }
    }

    /// How many recent frames the encoder keeps to refer to. A frame can be invalidated and
    /// the stream carry on without a keyframe only while an older one is still among them.
    pub fn short_term(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_short_term(self.enc) }
    }

    /// How many long-term frames the encoder agreed to keep (at most what was asked for).
    pub fn long_term(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_long_term(self.enc) }
    }

    /// How many encoder engines the card has for this codec.
    pub fn engines(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_engines(self.enc) }
    }

    /// The split the encoder was opened with, as [`Config::split`] counts it (0 where the
    /// driver was left to choose, also after it refused what was asked).
    pub fn split(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_split(self.enc) }
    }

    /// Encode input `idx`; returns the bitstream and whether it is a keyframe.
    pub fn encode(&mut self, idx: usize, timestamp: u64, force_idr: bool) -> Result<(&[u8], bool)> {
        let made = self.encode_how(idx, timestamp, How { idr: force_idr, ..How::default() })?;
        Ok((made.data, made.key))
    }

    /// Encode input `idx` as `how` says.
    pub fn encode_how(&mut self, idx: usize, timestamp: u64, how: How) -> Result<Made<'_>> {
        let (mut data, mut size, mut key, mut long_term) = (std::ptr::null(), 0u32, 0, 0u32);
        let mark = how.mark.map_or(-1, |m| m as c_int);
        // SAFETY: the returned bytes are the encoder's own buffer, valid until the next call,
        // which the borrow of `self` enforces.
        unsafe {
            if rm_nvenc_encode(self.enc, idx as c_int, timestamp, how.idr as c_int, how.first as c_int, mark, how.refer, &mut data, &mut size, &mut key, &mut long_term) != 0 {
                bail!("{}", self.last_error());
            }
            Ok(Made {
                data: std::slice::from_raw_parts(data, size as usize),
                key: key != 0,
                marked: (long_term >> 31 != 0).then_some(long_term >> 16 & 0xff),
                referred: long_term & 0xffff,
                qp: rm_nvenc_last_qp(self.enc),
            })
        }
    }

    pub fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        // SAFETY: a live encoder.
        if unsafe { rm_nvenc_set_bitrate(self.enc, bitrate) } != 0 {
            bail!("{}", self.last_error());
        }
        Ok(())
    }

    /// [`FrameEncoder::encode_refined`]. `qp` is on the HEVC scale; for AV1 it is scaled to
    /// AV1's ([`nvenc_const_qp`]).
    pub fn encode_refined(&mut self, idx: usize, timestamp: u64, how: How, factor: u32, qp: u32) -> Result<Made<'_>> {
        let qp = nvenc_const_qp(self.codec, qp);
        // SAFETY: a live encoder.
        if unsafe { rm_nvenc_boost_begin(self.enc, factor, qp) } != 0 {
            bail!("{}", self.last_error());
        }
        let made = self.encode_how(idx, timestamp, how).map(|m| (m.data.as_ptr(), m.data.len(), m.key, m.marked, m.referred, m.qp));
        // Whatever came of the frame, the rate goes back.
        // SAFETY: as above.
        let back = unsafe { rm_nvenc_boost_end(self.enc) };
        let (ptr, len, key, marked, referred, qp) = made?;
        if back != 0 {
            bail!("{}", self.last_error());
        }
        // SAFETY: still the encoder's own bitstream copy, which a reconfigure doesn't touch and
        // which stays valid until the next encode (the borrow of `self` sees to that).
        let data = unsafe { std::slice::from_raw_parts(ptr, len) };
        Ok(Made { data, key, marked, referred, qp })
    }

    /// The frame with this timestamp was lost on the way: stop referring to it.
    pub fn invalidate(&mut self, timestamp: u64) -> Result<()> {
        // SAFETY: a live encoder.
        if unsafe { rm_nvenc_invalidate(self.enc, timestamp) } != 0 {
            bail!("{}", self.last_error());
        }
        Ok(())
    }
}

impl FrameEncoder for Encoder {
    fn note(&self) -> &str {
        &self.note
    }

    fn short_term(&self) -> u32 {
        Encoder::short_term(self)
    }

    fn long_term(&self) -> u32 {
        Encoder::long_term(self)
    }

    fn encode_how(&mut self, idx: usize, timestamp: u64, how: How) -> Result<Made<'_>> {
        Encoder::encode_how(self, idx, timestamp, how)
    }

    fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        Encoder::set_bitrate(self, bitrate)
    }

    fn can_refine(&self) -> bool {
        true
    }

    fn encode_refined(&mut self, idx: usize, timestamp: u64, how: How, factor: u32, qp: u32) -> Result<Made<'_>> {
        Encoder::encode_refined(self, idx, timestamp, how, factor, qp)
    }

    fn invalidate(&mut self, timestamp: u64) -> Result<()> {
        Encoder::invalidate(self, timestamp)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: ours, and not used again; the encoder goes before the context it lives in.
        unsafe {
            rm_nvenc_close(self.enc);
            #[cfg(not(windows))]
            rm_cuda_close(self.cuda);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_buffer_is_one_frame_unless_a_lower_rate_is_given() {
        assert_eq!(rate_buffer_divisor(240, 0), 240);
        assert_eq!(rate_buffer_divisor(60, 0), 60);
        assert_eq!(rate_buffer_divisor(0, 0), 60);
        assert_eq!(rate_buffer_divisor(240, 60), 60);
        assert_eq!(rate_buffer_divisor(144, 60), 60);
        // At or below the given rate it stays one frame's worth.
        assert_eq!(rate_buffer_divisor(60, 60), 60);
        assert_eq!(rate_buffer_divisor(30, 60), 30);
        assert_eq!(rate_buffer_divisor(0, 120), 60);
    }

    #[test]
    fn rate_buffer_in_bits() {
        // 300 Mbit/s at 240 Hz: 5 Mbit with 60, a quarter of that as one frame.
        assert_eq!(300_000_000 / rate_buffer_divisor(240, 60), 5_000_000);
        assert_eq!(300_000_000 / rate_buffer_divisor(240, 0), 1_250_000);
    }

    #[test]
    fn shared_default_keeps_one_frame() {
        assert_eq!(RATE_BUFFER_FPS.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[test]
    fn refining_quantiser_by_codec() {
        assert_eq!(nvenc_const_qp(Codec::Hevc, 24), 24);
        assert_eq!(nvenc_const_qp(Codec::Hevc, 60), 51);
        assert_eq!(nvenc_const_qp(Codec::Hevc, 0), 0);
        assert_eq!(nvenc_const_qp(Codec::Av1, 0), 0);
        assert_eq!(nvenc_const_qp(Codec::Av1, 1), 5);
        assert_eq!(nvenc_const_qp(Codec::Av1, 24), 120);
        assert_eq!(nvenc_const_qp(Codec::Av1, 28), 140);
        assert_eq!(nvenc_const_qp(Codec::Av1, 32), 160);
        assert_eq!(nvenc_const_qp(Codec::Av1, 51), 255);
    }
}
