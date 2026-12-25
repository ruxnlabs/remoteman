//! NVENC through NVIDIA's API directly (by way of the C wrapper in `shim/`): 8-bit (`NV12`,
//! 4:2:0 SDR) or 10-bit (`P010`, 4:2:0 or 4:4:4), HEVC or AV1, tuned for the lowest delay. On
//! Linux it is fed from CUDA memory that Vulkan wrote; on Windows from NV12/P010/ABGR10 textures
//! of a Direct3D 11 device.
//!
//! What a host needs of any encoder is the small [`FrameEncoder`] trait, and what it does with
//! a client's loss reports is [`recovery::Recovery`]; neither knows about NVIDIA, so another
//! encoder (AMF, QSV, Direct3D 12 Video Encode, VA-API) goes behind the same two.

pub mod amf;
pub mod recovery;

pub use recovery::recommended_dpb;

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

/// Inputs to [`choose_wan_encode_tuning`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodeTuningInput {
    pub codec_is_av1: bool,
    pub is_444: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Configured ceiling, independent of temporary bitrate changes after loss.
    pub bitrate_bps: u32,
    pub gaming: bool,
    /// Link metadata retained for callers. Recovery owns RTT-dependent decisions.
    pub wan_rtt_us: u64,
}

/// Quality and rate-control tuning for NVENC across gaming and desktop sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WanEncodeTuning {
    /// NVENC preset (`1` = P1, `2` = P2, `3` = P3, `4` = P4).
    pub preset: u32,
    /// Multi-pass mode (`0` = disabled, `1` = quarter-resolution 2-pass).
    pub multi_pass: u32,
    /// Enable Spatial Adaptive Quantisation (`NV_ENC_RC_PARAMS::enableAQ`).
    pub spatial_aq: bool,
    /// Spatial AQ strength (`1..=15` when enabled, `0` when disabled).
    pub aq_strength: u32,
    /// Split-frame encoding mode (`0` = auto, `3` = 3-strip forced).
    pub split_mode: u32,
    /// Whether still-picture static refinement (CONSTQP boost) is permitted.
    pub allow_refine: bool,
    /// VBV divisor in frames per second (`fps` in gaming mode, `min(fps, 60)` on the desktop).
    pub vbv_fps: u32,
    /// Emit HEVC VUI `bitstreamRestrictionFlag = 1` for zero-reorder low-latency decode.
    pub bitstream_restriction_vui: bool,
    /// First-keyframe VBV scale (`2` in gaming mode, `4` on the desktop).
    pub first_key_scale: u32,
    /// Encoded bit depth (`8` for 8-bit SDR `NV12` 4:2:0 fast-path, `10` for 10-bit `P010`/4:4:4/HDR).
    pub depth: u32,
}

impl Default for WanEncodeTuning {
    fn default() -> Self {
        Self {
            preset: 1,
            multi_pass: 0,
            spatial_aq: false,
            aq_strength: 0,
            split_mode: 0,
            allow_refine: true,
            vbv_fps: 0,
            bitstream_restriction_vui: true,
            first_key_scale: 4,
            depth: 10,
        }
    }
}

/// Choose encoder settings for the requested picture. Link RTT affects loss recovery,
/// but it must never move a desktop into the gaming profile or force an encoder restart.
///
/// Defaults `depth` to `10` for backward compatibility; chain [`WanEncodeTuning::with_depth`] or
/// call [`choose_wan_encode_tuning_for_depth`] to opt into the 8-bit SDR `NV12` fast-path.
pub fn choose_wan_encode_tuning(input: EncodeTuningInput) -> WanEncodeTuning {
    let fps = if input.fps == 0 { 60 } else { input.fps };
    let pixels = input.width as u64 * input.height as u64;
    let pixels_per_sec = pixels.saturating_mul(fps as u64);

    // 3-strip split encoding:
    // - HEVC 4:2:0 at all resolutions
    // - AV1 4:2:0 at >= 4K (>= 8 Mpx) always
    // - AV1 4:2:0 at >= 1440p (>= 3.5 Mpx) when gaming or high-refresh (>= 120 fps)
    // - 4:4:4 and <= 60 Hz non-gaming desktop AV1 below 4K stay auto (0) so scrolling pages
    //   don't pay +30% bits.
    let av1_split = pixels >= 8_000_000 || (pixels >= 3_500_000 && (input.gaming || fps >= 120));
    let split_mode = if !input.is_444 && (!input.codec_is_av1 || av1_split) {
        3
    } else {
        0
    };

    let (preset, multi_pass, spatial_aq, aq_strength) = if input.gaming && !input.is_444 {
        if input.bitrate_bps > 80_000_000 {
            // High-bitrate LAN Gaming Mode: run purely on dedicated NVENC silicon (P1, 1-pass,
            // no Spatial AQ) so CUDA/3D AQ shaders never contend with the game on the same GPU.
            // Gated on bitrate (not RTT) so transient link jitter cannot reopen the encoder.
            (1, 0, false, 0)
        } else {
            // WAN / bandwidth-constrained interactive gaming: always 1-pass for deterministic low
            // encode latency without second-pass p99 spikes on Ampere/Ada under 10-bit HDR and
            // >= 60 fps motion. P3 for normal loads (< 8 Mpx, < 400 Mpx/s, <= 90 fps) and P2 for
            // heavy loads (>= 8 Mpx, >= 400 Mpx/s, or > 90 fps), with moderate Spatial AQ (5).
            let heavy = pixels >= 8_000_000 || pixels_per_sec >= 400_000_000 || fps > 90;
            let preset = if heavy { 2 } else { 3 };
            (preset, 0, true, 5)
        }
    } else if !input.is_444 && input.bitrate_bps <= 80_000_000 {
        // Bandwidth-constrained 4:2:0 desktop and video: a looser latency budget permits
        // quarter-res 2-pass + P3/P4 + Spatial AQ 7. Skip quarter-res 2-pass when fps > 90 on
        // LAN (RTT < 8 ms) so high-refresh LAN stays 1-pass low-latency under a 50-80 Mb/s cap.
        let heavy = pixels >= 8_000_000 || pixels_per_sec >= 400_000_000;
        let preset = if heavy { 3 } else { 4 };
        let multi_pass = if fps > 90 && input.wan_rtt_us < 8_000 { 0 } else { 1 };
        (preset, multi_pass, true, 7)
    } else {
        (1, 0, false, 0)
    };

    WanEncodeTuning {
        preset,
        multi_pass,
        spatial_aq,
        aq_strength,
        split_mode,
        allow_refine: !input.gaming,
        vbv_fps: if input.gaming && input.bitrate_bps <= 80_000_000 { fps } else { fps.min(60) },
        bitstream_restriction_vui: !input.codec_is_av1,
        first_key_scale: if input.gaming { 2 } else { 4 },
        depth: 10,
    }
}

/// Like [`choose_wan_encode_tuning`], selecting the 8-bit SDR `NV12` fast-path (`depth == 8`,
/// 4:2:0 only) or 10-bit (`depth == 10`).
pub fn choose_wan_encode_tuning_for_depth(input: EncodeTuningInput, depth: u8) -> WanEncodeTuning {
    let mut tuning = choose_wan_encode_tuning(input);
    tuning.depth = if depth == 8 && !input.is_444 { 8 } else { 10 };
    tuning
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

#[repr(C)]
struct NvencTuning {
    multi_pass: u32,
    spatial_aq: u32,
    aq_strength: u32,
    bitstream_restriction_vui: u32,
    first_key_scale: u32,
    vbv_div: u32,
    depth: u32,
}

impl WanEncodeTuning {
    /// Select encoded bit depth (`8` for 8-bit SDR `NV12` 4:2:0, `10` otherwise).
    pub fn with_depth(mut self, depth: u8) -> Self {
        self.depth = if depth == 8 { 8 } else { 10 };
        self
    }

    fn raw(&self) -> NvencTuning {
        NvencTuning {
            multi_pass: self.multi_pass,
            spatial_aq: self.spatial_aq as u32,
            aq_strength: if self.spatial_aq { self.aq_strength.min(15) } else { 0 },
            bitstream_restriction_vui: self.bitstream_restriction_vui as u32,
            first_key_scale: self.first_key_scale,
            vbv_div: self.vbv_fps,
            depth: if self.depth == 8 { 8 } else { 10 },
        }
    }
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
    #[cfg_attr(not(windows), allow(dead_code))]
    const BT2020: [u32; 8] = [8500, 39850, 6550, 2300, 35400, 14600, 15635, 16450];
}

#[cfg(not(windows))]
unsafe extern "C" {
    fn rm_cuda_open(err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_cuda_open_pci(pci_bus_id: *const c_char, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_cuda_close(c: *mut c_void);
    fn rm_cuda_import(c: *mut c_void, fd: c_int, size: u64, devptr: *mut u64, err: *mut c_char, errlen: c_int) -> c_int;
    fn rm_nvenc_open(cuda: *mut c_void, cfg: *const Cfg, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_nvenc_open_v2(cuda: *mut c_void, cfg: *const Cfg, tuning: *const NvencTuning, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_nvenc_register(e: *mut c_void, devptr: u64, pitch: u32) -> c_int;
}

#[cfg(windows)]
unsafe extern "C" {
    fn rm_nvenc_open_d3d11(device: *mut c_void, cfg: *const Cfg, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_nvenc_open_d3d11_v2(device: *mut c_void, cfg: *const Cfg, tuning: *const NvencTuning, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn rm_nvenc_register_d3d11(e: *mut c_void, texture: *mut c_void) -> c_int;
}

unsafe extern "C" {
    fn rm_nvenc_error(e: *mut c_void) -> *const c_char;
    #[allow(clippy::too_many_arguments)]
    fn rm_nvenc_encode(e: *mut c_void, idx: c_int, ts: u64, force_idr: c_int, first: c_int, mark: c_int, refer: u32, data: *mut *const u8, size: *mut u32, key: *mut c_int, long_term: *mut u32) -> c_int;
    #[allow(clippy::too_many_arguments)]
    fn rm_nvenc_encode_scaled(e: *mut c_void, idx: c_int, ts: u64, force_idr: c_int, first: c_int, mark: c_int, refer: u32, vbv_scale: f32, data: *mut *const u8, size: *mut u32, key: *mut c_int, long_term: *mut u32) -> c_int;
    fn rm_nvenc_set_tuning(e: *mut c_void, tuning: *const NvencTuning) -> c_int;
    fn rm_nvenc_short_term(e: *mut c_void) -> u32;
    fn rm_nvenc_last_qp(e: *mut c_void) -> u32;
    fn rm_nvenc_long_term(e: *mut c_void) -> u32;
    fn rm_nvenc_engines(e: *mut c_void) -> u32;
    fn rm_nvenc_split(e: *mut c_void) -> u32;
    fn rm_nvenc_preset(e: *mut c_void) -> u32;
    fn rm_nvenc_multi_pass(e: *mut c_void) -> u32;
    fn rm_nvenc_spatial_aq(e: *mut c_void) -> u32;
    fn rm_nvenc_first_key_scale(e: *mut c_void) -> u32;
    fn rm_nvenc_depth(e: *mut c_void) -> u32;
    #[cfg(test)]
    fn rm_nvenc_cfg_size() -> u32;
    #[cfg(test)]
    fn rm_nvenc_tuning_size() -> u32;
    #[cfg(test)]
    fn rm_nvenc_resolve_depth(cfg: *const Cfg, tuning: *const NvencTuning) -> u32;
    #[cfg(test)]
    fn rm_nvenc_resolve_format(cfg: *const Cfg, tuning: *const NvencTuning, is_directx: c_int) -> u32;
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
    /// Like [`Self::encode_how`], with a per-frame VBV budget multiplier (`vbv_scale`, e.g.
    /// `1.75` for an LTR recovery frame, `2.0` for a WAN first IDR, `1.0` for normal frames).
    /// Encoders without per-frame VBV scaling fall back to [`Self::encode_how`].
    fn encode_scaled(&mut self, idx: usize, timestamp: u64, how: How, _vbv_scale: f32) -> Result<Made<'_>> {
        self.encode_how(idx, timestamp, how)
    }
    /// Encode at this many bits a second from the next frame on, with no keyframe.
    fn set_bitrate(&mut self, bitrate: u32) -> Result<()>;
    /// Update live-adjustable WAN tuning (VBV divisor, first-keyframe scale, Spatial AQ) on an
    /// open encoder where supported.
    fn set_tuning(&mut self, _tuning: &WanEncodeTuning) -> Result<()> {
        Ok(())
    }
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

    fn raw_with_tuning(&self, tuning: &WanEncodeTuning) -> Cfg {
        let mut raw = self.raw();
        if (1..=7).contains(&tuning.preset) {
            raw.preset = tuning.preset;
        }
        if raw.split == 0 {
            raw.split = tuning.split_mode;
        }
        if tuning.vbv_fps > 0 {
            raw.rate_buffer_div = tuning.vbv_fps;
        }
        raw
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

    /// As [`Self::new`], applying [`WanEncodeTuning`] (preset, 2-pass, Spatial AQ, HEVC VUI
    /// bitstream restriction, tight VBV divisor, split mode, and first-keyframe scale) with
    /// automatic graceful fallback on older GPUs/drivers.
    #[cfg(not(windows))]
    pub fn new_tuned(cfg: &Config, tuning: &WanEncodeTuning) -> Result<Self> {
        Self::new_tuned_on(None, cfg, tuning)
    }

    /// As [`Self::new_tuned`], targeting the CUDA device at `pci_bus_id` (e.g. `"0000:01:00.0"`)
    /// when given, or device `0` when `None`.
    #[cfg(not(windows))]
    pub fn new_tuned_on(pci_bus_id: Option<&str>, cfg: &Config, tuning: &WanEncodeTuning) -> Result<Self> {
        let mut err = [0 as c_char; 256];
        let raw = cfg.raw_with_tuning(tuning);
        let raw_tuning = tuning.raw();
        let bus = match pci_bus_id.filter(|s| !s.is_empty()) {
            Some(s) => Some(std::ffi::CString::new(s)?),
            None => None,
        };
        let bus_ptr = bus.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        // SAFETY: the wrapper's contract; `err` is a writable buffer of the given length and
        // `bus_ptr` (when non-null) outlives `rm_cuda_open_pci`.
        unsafe {
            let cuda = rm_cuda_open_pci(bus_ptr, err.as_mut_ptr(), 256);
            if cuda.is_null() {
                bail!("{}", text(&err));
            }
            let enc = rm_nvenc_open_v2(cuda, &raw, &raw_tuning, err.as_mut_ptr(), 256);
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

    /// As [`Self::new_d3d11_light`], applying [`WanEncodeTuning`] with automatic fallback on
    /// drivers that do not support 2-pass, Spatial AQ, or higher presets.
    ///
    /// # Safety
    /// As [`Self::new_d3d11`].
    #[cfg(windows)]
    pub unsafe fn new_d3d11_tuned(
        device: *mut c_void,
        cfg: &Config,
        hdr: bool,
        light: Option<HdrLight>,
        tuning: &WanEncodeTuning,
    ) -> Result<Self> {
        let mut err = [0 as c_char; 256];
        let mut raw = cfg.raw_with_tuning(tuning);
        raw.hdr_pq = hdr as u32;
        if let (true, Some(l)) = (hdr, light) {
            raw.hdr_light = 1;
            raw.hdr_chroma = HdrLight::BT2020;
            raw.hdr_max_lum = (l.peak * 10000.0).round().clamp(1.0, u32::MAX as f32) as u32;
            raw.hdr_min_lum = (l.min * 10000.0).round().max(0.0) as u32;
            raw.hdr_max_cll = l.max_cll;
            raw.hdr_max_fall = l.max_fall;
        }
        let raw_tuning = tuning.raw();
        // SAFETY: the wrapper's contract; `err` is a writable buffer of the given length.
        unsafe {
            let enc = rm_nvenc_open_d3d11_v2(device, &raw, &raw_tuning, err.as_mut_ptr(), 256);
            if enc.is_null() {
                bail!("{}", text(&err));
            }
            Ok(Self { cuda: std::ptr::null_mut(), enc, codec: cfg.codec, note: text(&err) })
        }
    }

    /// Register a texture of the encoder's size as an input: `NV12` (8-bit) or `P010` (10-bit) for
    /// 4:2:0, `R10G10B10A2` of BT.709/BT.2020 R'G'B' for 4:4:4. Returns the input's index.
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

    /// Preset number (`1..=7`) accepted by the NVENC driver after any fallback.
    pub fn preset(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_preset(self.enc) }
    }

    /// Multi-pass mode accepted by the NVENC driver (`0` = disabled, `1` = quarter-res, `2` = full).
    pub fn multi_pass(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_multi_pass(self.enc) }
    }

    /// Active Spatial AQ strength (`0` when disabled, `1..=15` when active).
    pub fn spatial_aq(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_spatial_aq(self.enc) }
    }

    /// Active first-keyframe scale (`2` on WAN, `4` on LAN).
    pub fn first_key_scale(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_first_key_scale(self.enc) }
    }

    /// Active encoded bit depth (`8` for NV12 SDR, `10` for P010/4:4:4/HDR).
    pub fn depth(&self) -> u32 {
        // SAFETY: a live encoder.
        unsafe { rm_nvenc_depth(self.enc) }
    }

    /// Update live-adjustable tuning (`first_key_scale`, `vbv_fps`, Spatial AQ) on an open session.
    pub fn set_tuning(&mut self, tuning: &WanEncodeTuning) -> Result<()> {
        let raw_tuning = tuning.raw();
        // SAFETY: a live encoder and a valid pointer for the duration of the call.
        if unsafe { rm_nvenc_set_tuning(self.enc, &raw_tuning) } != 0 {
            bail!("{}", self.last_error());
        }
        Ok(())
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

    /// Encode input `idx` as `how` says, applying a per-frame `vbv_scale` (such as `1.75` for an
    /// LTR recovery frame, `2.0` for a WAN first IDR, or `1.0` for a normal delta frame).
    pub fn encode_scaled(&mut self, idx: usize, timestamp: u64, how: How, vbv_scale: f32) -> Result<Made<'_>> {
        let (mut data, mut size, mut key, mut long_term) = (std::ptr::null(), 0u32, 0, 0u32);
        let mark = how.mark.map_or(-1, |m| m as c_int);
        // SAFETY: the returned bytes are the encoder's own buffer, valid until the next call,
        // which the borrow of `self` enforces.
        unsafe {
            if rm_nvenc_encode_scaled(self.enc, idx as c_int, timestamp, how.idr as c_int, how.first as c_int, mark, how.refer, vbv_scale, &mut data, &mut size, &mut key, &mut long_term) != 0 {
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

    fn encode_scaled(&mut self, idx: usize, timestamp: u64, how: How, vbv_scale: f32) -> Result<Made<'_>> {
        Encoder::encode_scaled(self, idx, timestamp, how, vbv_scale)
    }

    fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        Encoder::set_bitrate(self, bitrate)
    }

    fn set_tuning(&mut self, tuning: &WanEncodeTuning) -> Result<()> {
        Encoder::set_tuning(self, tuning)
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

    #[test]
    fn wan_gaming_quality_tuning_presets_and_aq() {
        // WAN Gaming 1728x1080@60 HEVC 4:2:0 -> P3, 1-pass (zero 2-pass p99 spikes), Spatial AQ 5,
        // 3-strip, no refine.
        let t_live = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 1728,
            height: 1080,
            fps: 60,
            bitrate_bps: 25_000_000,
            gaming: true,
            wan_rtt_us: 32_000,
        });
        assert_eq!(t_live.preset, 3);
        assert_eq!(t_live.multi_pass, 0);
        assert!(t_live.spatial_aq);
        assert_eq!(t_live.aq_strength, 5);
        assert_eq!(t_live.split_mode, 3);
        assert!(!t_live.allow_refine);
        assert_eq!(t_live.vbv_fps, 60);
        assert!(t_live.bitstream_restriction_vui);
        assert_eq!(t_live.first_key_scale, 2);

        // WAN Gaming 1080p60 HEVC 4:2:0 -> P3, 1-pass, Spatial AQ 5, 3-strip, no refine.
        let t = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 25_000_000,
            gaming: true,
            wan_rtt_us: 32_000,
        });
        assert_eq!(t.preset, 3);
        assert_eq!(t.multi_pass, 0);
        assert!(t.spatial_aq);
        assert_eq!(t.aq_strength, 5);
        assert_eq!(t.split_mode, 3);
        assert!(!t.allow_refine);
        assert_eq!(t.vbv_fps, 60);
        assert!(t.bitstream_restriction_vui);
        assert_eq!(t.first_key_scale, 2);

        // WAN Gaming 1080p120 HEVC 4:2:0 -> P2 (fps > 90), 1-pass, AQ 5, tight 120-fps VBV.
        let t1080_120 = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 1920,
            height: 1080,
            fps: 120,
            bitrate_bps: 35_000_000,
            gaming: true,
            wan_rtt_us: 32_000,
        });
        assert_eq!(t1080_120.preset, 2);
        assert_eq!(t1080_120.multi_pass, 0);
        assert!(t1080_120.spatial_aq);
        assert_eq!(t1080_120.aq_strength, 5);
        assert_eq!(t1080_120.vbv_fps, 120);
        assert_eq!(t1080_120.split_mode, 3);

        // WAN Gaming 1440p60 AV1 -> P3, 1-pass, AQ 5, 3-strip split enabled for >= 1440p gaming, no HEVC VUI.
        let t1440_60 = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: true,
            is_444: false,
            width: 2560,
            height: 1440,
            fps: 60,
            bitrate_bps: 30_000_000,
            gaming: true,
            wan_rtt_us: 32_000,
        });
        assert_eq!(t1440_60.preset, 3);
        assert_eq!(t1440_60.multi_pass, 0);
        assert!(t1440_60.spatial_aq);
        assert_eq!(t1440_60.aq_strength, 5);
        assert_eq!(t1440_60.split_mode, 3);
        assert!(!t1440_60.bitstream_restriction_vui);
        assert!(!t1440_60.allow_refine);
        assert_eq!(t1440_60.first_key_scale, 2);

        // Non-gaming desktop 1440p60 AV1 stays auto split (0) so scrolling pages avoid +30% bits.
        let t1440_60_desk = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: true,
            is_444: false,
            width: 2560,
            height: 1440,
            fps: 60,
            bitrate_bps: 30_000_000,
            gaming: false,
            wan_rtt_us: 32_000,
        });
        assert_eq!(t1440_60_desk.split_mode, 0);
        assert_eq!(t1440_60_desk.multi_pass, 1);

        // Non-gaming high-refresh 1440p120/240 AV1 gets 3-strip split; 1080p120 gaming AV1 stays auto (0).
        let t1440_120_av1_desk = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: true,
            is_444: false,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: 150_000_000,
            gaming: false,
            wan_rtt_us: 1_000,
        });
        assert_eq!(t1440_120_av1_desk.split_mode, 3);
        assert_eq!(t1440_120_av1_desk.multi_pass, 0);
        let t1080_120_av1_game = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: true,
            is_444: false,
            width: 1920,
            height: 1080,
            fps: 120,
            bitrate_bps: 35_000_000,
            gaming: true,
            wan_rtt_us: 32_000,
        });
        assert_eq!(t1080_120_av1_game.split_mode, 0);

        // WAN Gaming 1440p120 HEVC -> P2 (heavy pixel throughput + fps > 90), 1-pass, AQ 5, 3-strip.
        let t1440_120 = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: 45_000_000,
            gaming: true,
            wan_rtt_us: 32_000,
        });
        assert_eq!(t1440_120.preset, 2);
        assert_eq!(t1440_120.multi_pass, 0);
        assert!(t1440_120.spatial_aq);
        assert_eq!(t1440_120.aq_strength, 5);
        assert_eq!(t1440_120.split_mode, 3);
        assert_eq!(t1440_120.vbv_fps, 120);
        assert!(!t1440_120.allow_refine);
        assert_eq!(t1440_120.first_key_scale, 2);

        // WAN Gaming 4K60 AV1 -> P2 (>= 8 Mpx), 1-pass, AQ 5, 3-strip split enabled for AV1 >= 4K.
        let t4k_60 = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: true,
            is_444: false,
            width: 3840,
            height: 2160,
            fps: 60,
            bitrate_bps: 50_000_000,
            gaming: true,
            wan_rtt_us: 32_000,
        });
        assert_eq!(t4k_60.preset, 2);
        assert_eq!(t4k_60.multi_pass, 0);
        assert!(t4k_60.spatial_aq);
        assert_eq!(t4k_60.aq_strength, 5);
        assert_eq!(t4k_60.split_mode, 3);
        assert!(!t4k_60.bitstream_restriction_vui);
        assert_eq!(t4k_60.vbv_fps, 60);
        assert_eq!(t4k_60.first_key_scale, 2);

        // Non-gaming WAN desktop/video keeps P4/P3 + quarter-res 2-pass + Spatial AQ 7.
        let wan_desk_1080 = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 25_000_000,
            gaming: false,
            wan_rtt_us: 32_000,
        });
        assert_eq!(wan_desk_1080.preset, 4);
        assert_eq!(wan_desk_1080.multi_pass, 1);
        assert!(wan_desk_1080.spatial_aq);
        assert_eq!(wan_desk_1080.aq_strength, 7);
        assert!(wan_desk_1080.allow_refine);
        assert_eq!(wan_desk_1080.vbv_fps, 60);
        assert_eq!(wan_desk_1080.first_key_scale, 4);

        let wan_desk_4k = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 3840,
            height: 2160,
            fps: 60,
            bitrate_bps: 40_000_000,
            gaming: false,
            wan_rtt_us: 32_000,
        });
        assert_eq!(wan_desk_4k.preset, 3);
        assert_eq!(wan_desk_4k.multi_pass, 1);
        assert!(wan_desk_4k.spatial_aq);
        assert_eq!(wan_desk_4k.aq_strength, 7);
    }

    #[test]
    fn lan_desktop_and_444_tuning() {
        // LAN desktop 4:4:4 at 150 Mbps, 120 Hz -> P1, single-pass, no AQ, auto split, refine ON,
        // VBV capped at 60 fps, 4x first keyframe.
        let lan_444 = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: true,
            width: 3840,
            height: 2160,
            fps: 120,
            bitrate_bps: 150_000_000,
            gaming: false,
            wan_rtt_us: 1_000,
        });
        assert_eq!(lan_444.preset, 1);
        assert_eq!(lan_444.multi_pass, 0);
        assert!(!lan_444.spatial_aq);
        assert_eq!(lan_444.aq_strength, 0);
        assert_eq!(lan_444.split_mode, 0);
        assert!(lan_444.allow_refine);
        assert_eq!(lan_444.vbv_fps, 60);
        assert!(lan_444.bitstream_restriction_vui);
        assert_eq!(lan_444.first_key_scale, 4);

        // LAN desktop 4:2:0 HEVC at 150 Mbps, 120 Hz -> stays P1/single-pass/refine ON, still gets 3-strip.
        let lan_420 = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: 150_000_000,
            gaming: false,
            wan_rtt_us: 2_000,
        });
        assert_eq!(lan_420.preset, 1);
        assert_eq!(lan_420.multi_pass, 0);
        assert!(!lan_420.spatial_aq);
        assert_eq!(lan_420.split_mode, 3);
        assert!(lan_420.allow_refine);
        assert_eq!(lan_420.vbv_fps, 60);
        assert_eq!(lan_420.first_key_scale, 4);

        // An ordinary desktop keeps its still-picture and keyframe budgets on a slower link.
        let wan_444 = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: true,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: 50_000_000,
            gaming: false,
            wan_rtt_us: 32_000,
        });
        assert_eq!(wan_444.preset, 1);
        assert_eq!(wan_444.multi_pass, 0);
        assert!(!wan_444.spatial_aq);
        assert_eq!(wan_444.split_mode, 0);
        assert!(wan_444.allow_refine);
        assert_eq!(wan_444.vbv_fps, 60);
        assert_eq!(wan_444.first_key_scale, 4);
    }

    #[test]
    fn ultrawide_desktop_and_gaming_profiles_are_independent_of_link_jitter() {
        let picture = EncodeTuningInput {
            codec_is_av1: false, is_444: true, width: 3440, height: 1440, fps: 240,
            bitrate_bps: 300_000_000, gaming: false, wan_rtt_us: 0,
        };
        let desktop = choose_wan_encode_tuning(picture);
        assert_eq!((desktop.vbv_fps, desktop.first_key_scale, desktop.allow_refine), (60, 4, true));
        for bitrate_bps in [4_000_000, 45_000_000, 60_000_000, 300_000_000] {
            for wan_rtt_us in [7_076, 2_896, 8_938, 5_999, 6_000, 7_999, 8_000, 32_000] {
                let input = EncodeTuningInput { wan_rtt_us, bitrate_bps, ..picture };
                assert_eq!(choose_wan_encode_tuning(input), desktop);
                let game = choose_wan_encode_tuning(EncodeTuningInput { gaming: true, ..input });
                let expected_vbv = if bitrate_bps <= 80_000_000 { 240 } else { 60 };
                assert_eq!((game.vbv_fps, game.first_key_scale, game.allow_refine), (expected_vbv, 2, false));
                let video = EncodeTuningInput { is_444: false, ..input };
                let got_video = choose_wan_encode_tuning(video);
                let expected_mp = if bitrate_bps <= 80_000_000 && wan_rtt_us >= 8_000 { 1 } else { 0 };
                assert_eq!(got_video.multi_pass, expected_mp);
                assert_eq!(got_video.split_mode, 3);
                assert_eq!(
                    WanEncodeTuning { multi_pass: 0, ..got_video },
                    WanEncodeTuning { multi_pass: 0, ..choose_wan_encode_tuning(EncodeTuningInput { wan_rtt_us: 0, ..video }) },
                );
            }
        }

        // High-refresh LAN (fps > 90, RTT < 8 ms) under a 50-80 Mb/s cap skips quarter-res 2-pass.
        for bitrate_bps in [50_000_000, 80_000_000] {
            let lan_hi = choose_wan_encode_tuning(EncodeTuningInput {
                codec_is_av1: true, is_444: false, width: 2560, height: 1440, fps: 120,
                bitrate_bps, gaming: false, wan_rtt_us: 500,
            });
            assert_eq!(lan_hi.multi_pass, 0);
            assert_eq!(lan_hi.split_mode, 3);
            let wan_hi = choose_wan_encode_tuning(EncodeTuningInput {
                codec_is_av1: true, is_444: false, width: 2560, height: 1440, fps: 120,
                bitrate_bps, gaming: false, wan_rtt_us: 8_000,
            });
            assert_eq!(wan_hi.multi_pass, 1);
            assert_eq!(wan_hi.split_mode, 3);
            let lan_60 = choose_wan_encode_tuning(EncodeTuningInput {
                codec_is_av1: true, is_444: false, width: 2560, height: 1440, fps: 60,
                bitrate_bps, gaming: false, wan_rtt_us: 500,
            });
            assert_eq!(lan_60.multi_pass, 1);
            assert_eq!(lan_60.split_mode, 0);
        }
    }

    #[test]
    fn allow_refine_gating_and_config_raw_mapping() {
        // High-bitrate LAN gaming mode disables refine and runs P1 1-pass with no Spatial AQ
        // so CUDA/3D AQ shaders never compete with the game on the GPU.
        let gaming_lan = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: 150_000_000,
            gaming: true,
            wan_rtt_us: 1_000,
        });
        assert!(!gaming_lan.allow_refine);
        assert_eq!(gaming_lan.preset, 1);
        assert_eq!(gaming_lan.multi_pass, 0);
        assert!(!gaming_lan.spatial_aq);
        assert_eq!(gaming_lan.aq_strength, 0);
        assert_eq!(gaming_lan.vbv_fps, 60);

        // Constrained gaming mode (<= 80 Mbps) keeps P2/P3 + Spatial AQ 5.
        let gaming_wan = choose_wan_encode_tuning(EncodeTuningInput {
            bitrate_bps: 50_000_000,
            wan_rtt_us: 25_000,
            ..EncodeTuningInput {
                codec_is_av1: false,
                is_444: false,
                width: 2560,
                height: 1440,
                fps: 120,
                bitrate_bps: 150_000_000,
                gaming: true,
                wan_rtt_us: 1_000,
            }
        });
        assert!(!gaming_wan.allow_refine);
        assert_eq!(gaming_wan.preset, 2);
        assert_eq!(gaming_wan.multi_pass, 0);
        assert!(gaming_wan.spatial_aq);
        assert_eq!(gaming_wan.aq_strength, 5);
        assert_eq!(gaming_wan.vbv_fps, 120);

        // Crossing 8 ms is not a request for gaming.
        let wan_rtt = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: true,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 120_000_000,
            gaming: false,
            wan_rtt_us: 8_000,
        });
        assert!(wan_rtt.allow_refine);

        // The desktop still needs a sharp final frame at a low bitrate.
        let low_br = choose_wan_encode_tuning(EncodeTuningInput {
            codec_is_av1: false,
            is_444: true,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 60_000_000,
            gaming: false,
            wan_rtt_us: 500,
        });
        assert!(low_br.allow_refine);

        // Config::raw_with_tuning applies tuning preset, split (when cfg.split == 0), and vbv_fps,
        // while respecting an explicit cfg.split override (e.g. --split-encode 1).
        let cfg = Config {
            codec: Codec::Hevc,
            chroma444: false,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate: 40_000_000,
            preset: 1,
            long_term: 3,
            short_term: Some(4),
            slices: 0,
            split: 0,
        };
        let raw = cfg.raw_with_tuning(&gaming_wan);
        assert_eq!(raw.preset, 2);
        assert_eq!(raw.split, 3);
        assert_eq!(raw.rate_buffer_div, 120);
        let raw_t = gaming_wan.raw();
        assert_eq!(raw_t.multi_pass, 0);
        assert_eq!(raw_t.spatial_aq, 1);
        assert_eq!(raw_t.aq_strength, 5);
        assert_eq!(raw_t.bitstream_restriction_vui, 1);
        assert_eq!(raw_t.first_key_scale, 2);
        assert_eq!(raw_t.vbv_div, 120);
        assert_eq!(raw_t.depth, 10);

        let raw_lan = gaming_lan.raw();
        assert_eq!(raw_lan.spatial_aq, 0);
        assert_eq!(raw_lan.aq_strength, 0);

        let cfg_explicit_split = Config { split: 1, ..cfg };
        assert_eq!(cfg_explicit_split.raw_with_tuning(&gaming_wan).split, 1);
    }

    #[test]
    fn eight_bit_sdr_tuning_and_nvenc_shim_abi() {
        const NV_ENC_BUFFER_FORMAT_NV12: u32 = 0x0000_0001;
        const NV_ENC_BUFFER_FORMAT_YUV420_10BIT: u32 = 0x0001_0000;
        const NV_ENC_BUFFER_FORMAT_YUV444_10BIT: u32 = 0x0010_0000;
        const NV_ENC_BUFFER_FORMAT_ABGR10: u32 = 0x2000_0000;

        // C/Rust FFI struct sizes must match byte-for-byte.
        // SAFETY: pure size queries with no pointer dereferences.
        unsafe {
            assert_eq!(std::mem::size_of::<Cfg>() as u32, rm_nvenc_cfg_size());
            assert_eq!(std::mem::size_of::<NvencTuning>() as u32, rm_nvenc_tuning_size());
        }

        // Default WanEncodeTuning and choose_wan_encode_tuning keep 10-bit for compatibility.
        assert_eq!(WanEncodeTuning::default().depth, 10);
        let input_420 = EncodeTuningInput {
            codec_is_av1: false,
            is_444: false,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: 35_000_000,
            gaming: true,
            wan_rtt_us: 25_000,
        };
        let t10 = choose_wan_encode_tuning(input_420);
        assert_eq!(t10.depth, 10);
        assert_eq!(t10.raw().depth, 10);

        // Chaining with_depth(8) and choose_wan_encode_tuning_for_depth(input, 8) enable 8-bit.
        let t8 = t10.with_depth(8);
        assert_eq!(t8.depth, 8);
        assert_eq!(t8.raw().depth, 8);
        assert_eq!(choose_wan_encode_tuning_for_depth(input_420, 8), t8);
        assert_eq!(t10.with_depth(10).depth, 10);
        assert_eq!(t10.with_depth(0).depth, 10);

        // 4:4:4 always stays 10-bit in choose_wan_encode_tuning_for_depth.
        let input_444 = EncodeTuningInput { is_444: true, ..input_420 };
        assert_eq!(choose_wan_encode_tuning_for_depth(input_444, 8).depth, 10);

        // Verify nvenc_shim.c depth & NV_ENC_BUFFER_FORMAT resolution directly across FFI.
        let cfg_hevc_420 = Config {
            codec: Codec::Hevc,
            chroma444: false,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate: 20_000_000,
            preset: 4,
            long_term: 3,
            short_term: Some(4),
            slices: 0,
            split: 3,
        };
        let raw_hevc_sdr = cfg_hevc_420.raw();
        let mut raw_hevc_hdr = cfg_hevc_420.raw();
        raw_hevc_hdr.hdr_pq = 1;
        let raw_hevc_444 = Config { chroma444: true, ..cfg_hevc_420 }.raw();
        let raw_av1_sdr = Config { codec: Codec::Av1, ..cfg_hevc_420 }.raw();

        let raw_t8 = t8.raw();
        let raw_t10 = t10.raw();
        let raw_t0 = NvencTuning { depth: 0, ..t10.raw() };

        // SAFETY: all pointers reference live stack values for the duration of each call.
        unsafe {
            // Legacy NULL tuning and depth == 0 both resolve to 10-bit P010.
            assert_eq!(rm_nvenc_resolve_depth(&raw_hevc_sdr, std::ptr::null()), 10);
            assert_eq!(rm_nvenc_resolve_depth(&raw_hevc_sdr, &raw_t0), 10);
            assert_eq!(rm_nvenc_resolve_format(&raw_hevc_sdr, &raw_t0, 0), NV_ENC_BUFFER_FORMAT_YUV420_10BIT);
            assert_eq!(rm_nvenc_resolve_format(&raw_hevc_sdr, &raw_t10, 1), NV_ENC_BUFFER_FORMAT_YUV420_10BIT);

            // 8-bit SDR 4:2:0 selects NV12 on both CUDA and Direct3D 11 for HEVC and AV1.
            assert_eq!(rm_nvenc_resolve_depth(&raw_hevc_sdr, &raw_t8), 8);
            assert_eq!(rm_nvenc_resolve_format(&raw_hevc_sdr, &raw_t8, 0), NV_ENC_BUFFER_FORMAT_NV12);
            assert_eq!(rm_nvenc_resolve_format(&raw_hevc_sdr, &raw_t8, 1), NV_ENC_BUFFER_FORMAT_NV12);
            assert_eq!(rm_nvenc_resolve_depth(&raw_av1_sdr, &raw_t8), 8);
            assert_eq!(rm_nvenc_resolve_format(&raw_av1_sdr, &raw_t8, 0), NV_ENC_BUFFER_FORMAT_NV12);
            assert_eq!(rm_nvenc_resolve_format(&raw_av1_sdr, &raw_t8, 1), NV_ENC_BUFFER_FORMAT_NV12);

            // HDR PQ and 4:4:4 stay 10-bit even if tuning.depth == 8 is passed.
            assert_eq!(rm_nvenc_resolve_depth(&raw_hevc_hdr, &raw_t8), 10);
            assert_eq!(rm_nvenc_resolve_format(&raw_hevc_hdr, &raw_t8, 1), NV_ENC_BUFFER_FORMAT_YUV420_10BIT);
            assert_eq!(rm_nvenc_resolve_depth(&raw_hevc_444, &raw_t8), 10);
            assert_eq!(rm_nvenc_resolve_format(&raw_hevc_444, &raw_t8, 0), NV_ENC_BUFFER_FORMAT_YUV444_10BIT);
            assert_eq!(rm_nvenc_resolve_format(&raw_hevc_444, &raw_t8, 1), NV_ENC_BUFFER_FORMAT_ABGR10);
        }
    }
}
