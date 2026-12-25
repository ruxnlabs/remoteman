//! Encode: the picture's NV12 (8-bit SDR) or P010 (10-bit SDR/HDR) texture into HEVC or AV1.
//! The rest of the host knows only [`open`] and the `FrameEncoder` it returns; which vendor's
//! encoder is behind it is decided here.
//!
//! On an NVIDIA card that is NVENC (`remoteman-encode`), which keeps long-term frames and can
//! be told to stop referring to a lost one, so a loss is answered without a keyframe. On an AMD
//! card it is AMD's AMF (`remoteman-encode::amf`, HEVC and AV1, 8/10-bit SDR & HDR10), falling
//! back to Direct3D 12 Video Encode (`d3d12enc.rs`, `d3d12av1.rs`) and then Media Foundation
//! (`mf.rs`). `--encoder nvenc|amf|mf|d3d12` asks for one of them whatever the card.

use std::path::PathBuf;

use anyhow::{Context, Result};
use remoteman_core::{Chroma, Codec, Mode};
use remoteman_encode::{Config, EncodeTuningInput, Encoder, FrameEncoder, How, WanEncodeTuning, choose_wan_encode_tuning_for_depth, recommended_dpb};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW, LoadLibraryW};
use windows::core::{HSTRING, Interface, w};

use crate::capture::Gpu;

/// What this host encodes: 10-bit 4:2:0/4:4:4 (SDR or HDR) and 8-bit 4:2:0 SDR (`NV12`
/// fast-path). HEVC 4:4:4 goes only through NVENC, on a card whose NVENC has it (the encoder says
/// when it is opened; where it doesn't, the next mode the client offered is taken).
pub const MODES: [Mode; 5] = [
    Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
    Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
    Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
    Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 },
    Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 },
];

pub struct Settings {
    pub mode: Mode,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    /// BT.2020 PQ rather than BT.709 (only where [`can_hdr`] said so).
    pub hdr: bool,
    /// What an HDR stream says of the picture's light (mastering display, MaxCLL, MaxFALL).
    pub light: Option<remoteman_encode::HdrLight>,
}

/// Interactive gaming flag and smoothed path RTT. Only explicit gaming selects the gaming DPB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WanContext {
    pub gaming: bool,
    pub rtt_us: u64,
}

/// Requested NVENC parameters. The driver may grant fewer references; recovery uses the
/// granted counts, while reopening compares what we would actually request again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NvencSettings {
    pub tuning: WanEncodeTuning,
    dpb: (u32, u32),
}

impl NvencSettings {
    pub fn for_stream(mode: Mode, width: u32, height: u32, fps: u32, bitrate: u32, wan: WanContext) -> Self {
        Self {
            tuning: tuning_for(mode, width, height, fps, bitrate, wan),
            dpb: recommended_dpb(mode.codec == Codec::Av1, width, height, wan.gaming),
        }
    }

    fn default_for(s: &Settings) -> Self {
        Self::for_stream(s.mode, s.width, s.height, s.fps, s.bitrate, WanContext::default())
    }

    /// The mode and picture size are fixed for the lifetime of the converter.
    pub fn needs_reopen(&self, next: &Self) -> bool {
        self.dpb != next.dpb
            || self.tuning.preset != next.tuning.preset
            || self.tuning.multi_pass != next.tuning.multi_pass
            || self.tuning.bitstream_restriction_vui != next.tuning.bitstream_restriction_vui
            || self.tuning.split_mode != next.tuning.split_mode
            || self.tuning.depth != next.tuning.depth
    }

    /// Keep the open encoder's init parameters while a reopen is pending. Refinement is a
    /// host decision and takes effect even if the driver declines a live update.
    pub fn update_live(&mut self, next: &Self, retry: bool, apply: impl FnOnce(&WanEncodeTuning) -> Result<()>) -> Result<()> {
        self.tuning.allow_refine = next.tuning.allow_refine;
        let live = WanEncodeTuning {
            vbv_fps: next.tuning.vbv_fps,
            first_key_scale: next.tuning.first_key_scale,
            spatial_aq: next.tuning.spatial_aq,
            aq_strength: next.tuning.aq_strength,
            ..self.tuning
        };
        // A failed call can already have changed the first-key scale. Reapply the full
        // live set on retry, even if the user has since switched back to the old profile.
        if retry || live != self.tuning {
            apply(&live)?;
            self.tuning = live;
        }
        Ok(())
    }
}

/// Compute NVENC quality, multi-pass, Spatial AQ, split-encode, and VBV tuning for the given
/// picture parameters and link context, honoring any explicit `--split-encode` override.
pub fn tuning_for(mode: Mode, width: u32, height: u32, fps: u32, bitrate: u32, wan: WanContext) -> WanEncodeTuning {
    tuning_for_split(SPLIT.load(std::sync::atomic::Ordering::Relaxed), mode, width, height, fps, bitrate, wan)
}

fn tuning_for_split(split_said: u32, mode: Mode, width: u32, height: u32, fps: u32, bitrate: u32, wan: WanContext) -> WanEncodeTuning {
    let mut tuning = choose_wan_encode_tuning_for_depth(
        EncodeTuningInput {
            codec_is_av1: mode.codec == Codec::Av1,
            is_444: mode.chroma == Chroma::C444,
            width,
            height,
            fps,
            bitrate_bps: bitrate,
            gaming: wan.gaming,
            wan_rtt_us: wan.rtt_us,
        },
        mode.depth,
    );
    let split = split_for(split_said, mode, width, height, wan.gaming, fps);
    if split_said != u32::MAX || split != 0 {
        tuning.split_mode = split;
    }
    tuning
}

/// Whether the encoder this GPU gets can say BT.2020 PQ in its stream: NVENC, AMD AMF and
/// Direct3D 12 encoders (AMD/Intel/NVIDIA) can; Media Foundation's encoders are not told (not
/// built), so their pictures stay SDR.
pub fn can_hdr(gpu: &Gpu) -> bool {
    const INTEL: u32 = 0x8086;
    match WHICH.load(std::sync::atomic::Ordering::Relaxed) {
        NVENC | AMF | D3D12 => true,
        ANY_MAKERS => false,
        _ => gpu.vendor == NVIDIA || gpu.vendor == AMD || gpu.vendor == INTEL,
    }
}

/// What an HDR stream says about its light, from what the host knows of the monitor it
/// captures (the frame channel's metadata, which the driver fills from the monitor's EDID):
/// - mastering display: BT.2020 primaries and D65 white (the picture is converted to them,
///   whatever the monitor's own gamut); peak luminance the monitor's, or PQ's usual 1000 nits
///   if the driver gives none; black level the monitor's, or 0.0001 nits;
/// - MaxCLL: that peak (a desktop can show anything up to it; the real figure isn't measured);
/// - MaxFALL: the monitor's if it gives one, else SDR white (a screen full of SDR white is what
///   a desktop's brightest frame averages to), never above the peak.
pub fn hdr_light(meta: &crate::vdd::Metadata, sdr_white: f32) -> remoteman_encode::HdrLight {
    let peak = if meta.max_nits >= 50.0 { meta.max_nits.min(10000.0) } else { 1000.0 };
    let min = if meta.min_nits > 0.0 && meta.min_nits < 1.0 { meta.min_nits } else { 0.0001 };
    let fall = if meta.max_fall >= 1.0 { meta.max_fall } else { sdr_white };
    remoteman_encode::HdrLight { peak, min, max_cll: peak.round() as u32, max_fall: fall.min(peak).round() as u32 }
}

/// `--split-encode`: how many strips NVENC cuts a picture into, one to each of the card's
/// encoder engines (`remoteman_encode::Config::split`); `u32::MAX` until it is said.
pub static SPLIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// The split for a picture: what `--split-encode` said, else what was measured to cost the
/// picture little or nothing (RTX 5090, three engines, 2026-12-16; `splittest.rs` and
/// `tools/split-quality.py`: bits for the same PSNR against the driver's own choice, which is no
/// strips below 3840x2160 and two there). Three strips are taken by a card with fewer engines as
/// all it has.
/// - HEVC 4:2:0, any size: three strips. 2.7 ms to 2.0 at 3840x2160, 2.2 to 1.2 at 2560x1440, 1.4
///   to 0.9 at 1920x1080; from 11% fewer bits to 8% more, moving game pictures or a scrolling page.
/// - AV1 at 3840x2160 and larger (>= 8 Mpx): three strips. 2.7 ms to 2.0; within a few percent
///   of the bits.
/// - AV1 at 2560x1440 and larger (>= 3.5 Mpx) when gaming or high-refresh (>= 120 fps): three
///   strips. 2.3 ms to 1.2 at 2560x1440 (+5% bits on games).
/// - AV1 below that (or <= 60 Hz non-gaming desktop below 4K): the driver's choice so scrolling
///   pages don't pay 30% more bits.
/// - 4:4:4: the driver's choice. At 3840x2160 a third strip made it no faster (3.9 ms) and its
///   frames larger; below that it is faster (3.3 ms to 1.7 at 2560x1440) but the picture was not
///   measured.
fn split_for(said: u32, mode: Mode, width: u32, height: u32, gaming: bool, fps: u32) -> u32 {
    let fps = if fps == 0 { 60 } else { fps };
    let pixels = width as u64 * height as u64;
    let large = pixels >= 8_000_000;
    let qhd_fast = pixels >= 3_500_000 && (gaming || fps >= 120);
    match said {
        u32::MAX if mode.chroma == Chroma::C444 => 0,
        u32::MAX if mode.codec == Codec::Av1 && !large && !qhd_fast => 0,
        u32::MAX => 3,
        said => said,
    }
}

/// Which encoder backend to open for a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Nvenc,
    Amf,
    D3D12,
    Mf,
}

/// The `(mode, backend)` attempts to try in order for a client's offered `modes`.
///
/// On AMD cards (`AUTO`), AMD AMF is tried across every offered 4:2:0 mode first (HEVC and AV1,
/// 8-bit/10-bit SDR & HDR10), then Direct3D 12 Video Encode (AV1 only when `--d3d12-av1` is on),
/// and finally Media Foundation for SDR 4:2:0. `--encoder d3d12` skips AMF and keeps Direct3D 12
/// ahead of Media Foundation across every offered mode: AMD's Media Foundation AV1 encoder
/// (`AMDav1Encoder`) is slower than Direct3D 12 HEVC, cannot invalidate reference frames, and
/// overshoots the target bitrate on busy scenes.
pub(crate) fn plan(which: u8, vendor: u32, d3d12_av1: bool, hdr: bool, modes: &[Mode]) -> Vec<(Mode, Backend)> {
    // HDR10 always requires 10-bit encoding; never negotiate an 8-bit mode for HDR.
    let valid = |m: &&Mode| MODES.contains(m) && (!hdr || m.depth == 10);
    let mut out = Vec::new();
    match which {
        NVENC => {
            for &mode in modes.iter().filter(valid) {
                out.push((mode, Backend::Nvenc));
            }
        }
        AMF => {
            for &mode in modes.iter().filter(valid) {
                if mode.chroma != Chroma::C444 {
                    out.push((mode, Backend::Amf));
                }
            }
        }
        ANY_MAKERS => {
            if !hdr {
                for &mode in modes.iter().filter(valid) {
                    if mode.chroma != Chroma::C444 {
                        out.push((mode, Backend::Mf));
                    }
                }
            }
        }
        D3D12 if vendor == AMD => {
            plan_amd_d3d12(d3d12_av1, hdr, modes, &mut out);
        }
        D3D12 => {
            // Non-AMD (e.g. Intel Arc): keep per-mode fallback to Media Foundation for AV1/HEVC
            // SDR so a client offering AV1 first still gets Intel's Media Foundation AV1 encoder.
            for &mode in modes.iter().filter(valid) {
                if mode.codec == Codec::Av1 && !hdr {
                    if d3d12_av1 {
                        out.push((mode, Backend::D3D12));
                    }
                    out.push((mode, Backend::Mf));
                } else if mode.codec == Codec::Hevc && mode.chroma == Chroma::C420 && !hdr {
                    out.push((mode, Backend::D3D12));
                    out.push((mode, Backend::Mf));
                } else {
                    out.push((mode, Backend::D3D12));
                }
            }
        }
        _ if vendor == NVIDIA => {
            for &mode in modes.iter().filter(valid) {
                out.push((mode, Backend::Nvenc));
                if !hdr && mode.chroma != Chroma::C444 {
                    out.push((mode, Backend::Mf));
                }
            }
        }
        _ if vendor == AMD => {
            plan_amd_auto(d3d12_av1, hdr, modes, &mut out);
        }
        _ => {
            if !hdr {
                for &mode in modes.iter().filter(valid) {
                    if mode.chroma != Chroma::C444 {
                        out.push((mode, Backend::Mf));
                    }
                }
            }
        }
    }
    out
}

fn plan_amd_auto(d3d12_av1: bool, hdr: bool, modes: &[Mode], out: &mut Vec<(Mode, Backend)>) {
    let valid = |m: &&Mode| MODES.contains(m) && (!hdr || m.depth == 10);
    // Pass 1: AMD AMF across every offered 4:2:0 mode (both HEVC and AV1, SDR & HDR10).
    for &mode in modes.iter().filter(valid) {
        if mode.chroma != Chroma::C444 {
            out.push((mode, Backend::Amf));
        }
    }
    // Pass 2 & 3: Direct3D 12 fallback, then Media Foundation (SDR 4:2:0 only).
    plan_amd_d3d12(d3d12_av1, hdr, modes, out);
}

fn plan_amd_d3d12(d3d12_av1: bool, hdr: bool, modes: &[Mode], out: &mut Vec<(Mode, Backend)>) {
    let valid = |m: &&Mode| MODES.contains(m) && (!hdr || m.depth == 10);
    // Pass 1: Direct3D 12 across every offered 4:2:0 mode (AV1 only when `--d3d12-av1` is on).
    for &mode in modes.iter().filter(valid) {
        if mode.chroma == Chroma::C444 {
            continue;
        }
        if mode.codec == Codec::Av1 && !d3d12_av1 {
            continue;
        }
        out.push((mode, Backend::D3D12));
    }
    // Pass 2: Media Foundation fallback (SDR 4:2:0 only) if no Direct3D 12 encoder opened.
    if !hdr {
        for &mode in modes.iter().filter(valid) {
            if mode.chroma != Chroma::C444 {
                out.push((mode, Backend::Mf));
            }
        }
    }
}

/// The `(mode, backend)` attempts for `gpu`, using the active `--encoder` and `--d3d12-av1` flags.
pub(crate) fn plan_for(gpu: &Gpu, hdr: bool, modes: &[Mode]) -> Vec<(Mode, Backend)> {
    plan(WHICH.load(std::sync::atomic::Ordering::Relaxed), gpu.vendor, crate::d3d12av1::enabled(), hdr, modes)
}

/// Open one specific `(mode, backend)` encoder for `input`, applying WAN/gaming tuning where supported.
pub(crate) fn open_backend_tuned(gpu: &Gpu, input: &ID3D11Texture2D, settings: &Settings, backend: Backend, nvenc: NvencSettings) -> Result<Box<dyn FrameEncoder>> {
    anyhow::ensure!(MODES.contains(&settings.mode), "this host doesn't encode {:?}", settings.mode);
    anyhow::ensure!(!settings.hdr || settings.mode.depth == 10, "HDR requires 10-bit encoding, not {:?}", settings.mode);
    match backend {
        Backend::Nvenc => nvidia::open(gpu, input, settings, nvenc).with_context(|| format!("NVENC on {}", gpu.adapter)),
        Backend::Amf => {
            let e = amf_tried(gpu, input, settings, nvenc).with_context(|| format!("AMF on {}", gpu.adapter))?;
            tracing::info!(note = e.note(), "encoder");
            Ok(e)
        }
        Backend::D3D12 => {
            let e = d3d12_tried(gpu, input, settings).with_context(|| format!("Direct3D 12 Video Encode on {}", gpu.adapter))?;
            tracing::info!(note = e.note(), "encoder");
            Ok(e)
        }
        Backend::Mf => {
            anyhow::ensure!(settings.mode.chroma != Chroma::C444 && !settings.hdr, "4:4:4 and HDR aren't supported by Media Foundation's encoder");
            crate::mf::Encoder::open(gpu, input, settings)
                .map(|e| Box::new(e) as Box<dyn FrameEncoder>)
                .with_context(|| format!("Media Foundation's {:?} encoder on {}", settings.mode.codec, gpu.adapter))
        }
    }
}

/// Open one specific `(mode, backend)` encoder for `input`.
#[allow(dead_code)]
pub(crate) fn open_backend(gpu: &Gpu, input: &ID3D11Texture2D, settings: &Settings, backend: Backend) -> Result<Box<dyn FrameEncoder>> {
    open_backend_tuned(gpu, input, settings, backend, NvencSettings::default_for(settings))
}

/// An encoder and its selected backend for pictures drawn into `input`, applying WAN/gaming
/// tuning where supported.
pub(crate) fn open_tuned(gpu: &Gpu, input: &ID3D11Texture2D, settings: &Settings, nvenc: NvencSettings) -> Result<(Box<dyn FrameEncoder>, Backend)> {
    anyhow::ensure!(MODES.contains(&settings.mode), "this host doesn't encode {:?}", settings.mode);
    anyhow::ensure!(!settings.hdr || settings.mode.depth == 10, "HDR requires 10-bit encoding, not {:?}", settings.mode);
    let attempts = plan_for(gpu, settings.hdr, std::slice::from_ref(&settings.mode));
    if attempts.is_empty() {
        anyhow::bail!("{:?} (hdr={}) isn't supported on {}", settings.mode, settings.hdr, gpu.adapter);
    }
    let mut errors = Vec::new();
    for (_, backend) in attempts {
        match open_backend_tuned(gpu, input, settings, backend, nvenc) {
            Ok(encoder) => return Ok((encoder, backend)),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    anyhow::bail!("{}", errors.join("; and "))
}

/// An encoder for pictures drawn into `input`, a texture of `gpu`'s device (NV12 for 8-bit SDR,
/// P010 for 10-bit SDR/HDR, or for 4:4:4 10-bit R'G'B' that NVENC converts with the matrix the
/// stream says: BT.709, or BT.2020 for HDR). The input's index for `encode_how` is 0.
pub fn open(gpu: &Gpu, input: &ID3D11Texture2D, settings: &Settings) -> Result<Box<dyn FrameEncoder>> {
    open_tuned(gpu, input, settings, NvencSettings::default_for(settings)).map(|(encoder, _)| encoder)
}

/// Direct3D 12 Video Encode, given the stream only once it has made a picture: a driver can take
/// every argument and still give nothing back (Intel's, for an Arc card in a guest, wrote 0 bytes
/// a frame), and the caller then has another encoder. The trial encoder is put away and a fresh
/// one opened, so that the stream starts at its first frame.
/// AV1 goes to `d3d12av1.rs` (which refuses unless it was turned on), the rest to `d3d12enc.rs`.
fn d3d12_tried(gpu: &Gpu, input: &ID3D11Texture2D, settings: &Settings) -> Result<Box<dyn FrameEncoder>> {
    let open = || -> Result<Box<dyn FrameEncoder>> {
        Ok(if settings.mode.codec == Codec::Av1 {
            Box::new(crate::d3d12av1::Encoder::open(gpu, input, settings)?) as Box<dyn FrameEncoder>
        } else {
            Box::new(crate::d3d12enc::Encoder::open(gpu, input, settings)?) as Box<dyn FrameEncoder>
        })
    };
    let mut trial = open()?;
    trial.encode_how(0, 0, How { idr: true, ..How::default() }).context("its trial picture")?;
    drop(trial);
    open()
}

/// AMD AMF, given the stream only once it has made a non-empty trial keyframe: if `amfrt64.dll`
/// is missing or refuses a mode (such as AV1 on older AMD iGPUs), the caller falls back cleanly
/// to the next candidate encoder.
fn amf_tried(gpu: &Gpu, input: &ID3D11Texture2D, settings: &Settings, nvenc: NvencSettings) -> Result<Box<dyn FrameEncoder>> {
    let mut trial = amf::open(gpu, input, settings, nvenc)?;
    let made = trial.encode_how(0, 0, How { idr: true, first: true, ..How::default() }).context("its trial picture")?;
    anyhow::ensure!(!made.data.is_empty(), "AMF produced an empty trial keyframe");
    drop(trial);
    amf::open(gpu, input, settings, nvenc)
}

/// NVIDIA's PCI id.
const NVIDIA: u32 = 0x10de;
/// AMD's.
const AMD: u32 = 0x1002;
pub const AUTO: u8 = 0;
pub const NVENC: u8 = 1;
pub const ANY_MAKERS: u8 = 2;
/// Direct3D 12 Video Encode (`d3d12enc.rs`, and `d3d12av1.rs` for AV1 where `--d3d12-av1` turns
/// it on): any maker's GPU, with loss recovery and live rate changes. Asked for with `--encoder
/// d3d12`.
pub const D3D12: u8 = 3;
/// AMD Advanced Media Framework (`remoteman-encode::amf`): HEVC and AV1, 8/10-bit SDR & HDR10.
/// Asked for with `--encoder amf`; tried first on AMD cards under `auto`.
pub const AMF: u8 = 4;
/// Which encoder `--encoder` asked for; the card's own by default.
pub static WHICH: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(AUTO);

/// Where NVIDIA's encoder library was found.
#[allow(dead_code)]
pub fn library() -> Result<String> {
    nvidia::load()
}

/// Where the vendor encoder library for `gpu` was found, for `--probe`.
pub fn library_for(gpu: &Gpu) -> Result<String> {
    if gpu.vendor == AMD {
        amf::load()
    } else {
        nvidia::load()
    }
}

/// AMD AMF: AMD's encoder runtime (`amfrt64.dll`), through `remoteman-encode::amf`.
mod amf {
    use super::*;

    const LIBRARY: &str = "amfrt64.dll";

    /// Ensure `amfrt64.dll` is loaded into this process (reusing the standard search path, or
    /// falling back to the newest DriverStore/HostDriverStore package containing it).
    pub fn load() -> Result<String> {
        static LOADED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
        let mut loaded = LOADED.lock().unwrap();
        if let Some(from) = loaded.as_ref() {
            return Ok(from.clone());
        }
        let from = load_library()?;
        *loaded = Some(from.clone());
        Ok(from)
    }

    fn load_library() -> Result<String> {
        // SAFETY: loading a library by name, and then by full path from DriverStore.
        unsafe {
            if LoadLibraryW(w!("amfrt64.dll")).is_ok() {
                return Ok(format!("{LIBRARY} (the usual search path)"));
            }
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32");
            let mut looked = Vec::new();
            for store in ["DriverStore\\FileRepository", "HostDriverStore\\FileRepository"] {
                let store = system.join(store);
                looked.push(store.display().to_string());
                let Ok(packages) = std::fs::read_dir(&store) else { continue };
                let mut found: Vec<PathBuf> = packages
                    .flatten()
                    .map(|p| p.path().join(LIBRARY))
                    .filter(|p| p.is_file())
                    .collect();
                found.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
                if let Some(path) = found.pop() {
                    LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, LOAD_WITH_ALTERED_SEARCH_PATH)
                        .map(|_: HMODULE| ())
                        .with_context(|| format!("loading {}", path.display()))?;
                    return Ok(path.display().to_string());
                }
            }
            anyhow::bail!("{LIBRARY} is neither on the search path nor in a driver package under {}", looked.join(" or "))
        }
    }

    pub fn open(gpu: &Gpu, input: &ID3D11Texture2D, s: &Settings, nvenc: NvencSettings) -> Result<Box<dyn FrameEncoder>> {
        let from = load()?;
        let config = remoteman_encode::amf::AmfConfig {
            codec: if s.mode.codec == Codec::Av1 {
                remoteman_encode::Codec::Av1
            } else {
                remoteman_encode::Codec::Hevc
            },
            width: s.width,
            height: s.height,
            fps: s.fps,
            bitrate: s.bitrate,
            depth: s.mode.depth,
            hdr: s.hdr,
            light: s.light,
            long_term: nvenc.dpb.1,
            gaming: !nvenc.tuning.allow_refine,
        };
        // SAFETY: live device with multithread protection enabled and live texture of that device.
        let mut encoder = unsafe { remoteman_encode::amf::AmfEncoder::new_d3d11(gpu.device.as_raw(), &config) }?;
        let index = unsafe { encoder.add_texture(input.as_raw()) }.context("registering the picture's texture")?;
        anyhow::ensure!(index == 0, "the picture's texture became input {index}");
        tracing::debug!(
            library = %from,
            depth = encoder.depth(),
            short_term = encoder.short_term(),
            long_term = encoder.long_term(),
            "AMF"
        );
        Ok(Box::new(encoder))
    }
}

/// NVENC: NVIDIA's encoder, through `remoteman-encode`.
mod nvidia {
    use super::*;

    const LIBRARY: &str = "nvEncodeAPI64.dll";

    /// Make sure NVIDIA's encoder library is loaded into this process, and say from where.
    /// It is usually in System32. In a guest that borrows its GPU from the host (GPU-PV) the
    /// driver's files are only in the host's driver store, where the loader doesn't look, so
    /// it is looked for there; once it is loaded, the encoder wrapper finds it by name.
    pub fn load() -> Result<String> {
        // Keep one process-wide DLL reference so the shim can load it by name even on GPU-PV.
        // A failed lookup can be tried again after a driver becomes available.
        static LOADED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
        let mut loaded = LOADED.lock().unwrap();
        if let Some(from) = loaded.as_ref() {
            return Ok(from.clone());
        }
        let from = load_library()?;
        *loaded = Some(from.clone());
        Ok(from)
    }

    fn load_library() -> Result<String> {
        // SAFETY: loading a library by name, and then by full path.
        unsafe {
            if LoadLibraryW(w!("nvEncodeAPI64.dll")).is_ok() {
                return Ok(format!("{LIBRARY} (the usual search path)"));
            }
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32");
            let mut looked = Vec::new();
            for store in ["DriverStore\\FileRepository", "HostDriverStore\\FileRepository"] {
                let store = system.join(store);
                looked.push(store.display().to_string());
                let Ok(packages) = std::fs::read_dir(&store) else { continue };
                // NVIDIA's display driver packages: nv_dispi.inf_..., nvlt.inf_..., and so on.
                let mut found: Vec<PathBuf> = packages
                    .flatten()
                    .filter(|p| p.file_name().to_string_lossy().to_lowercase().starts_with("nv"))
                    .map(|p| p.path().join(LIBRARY))
                    .filter(|p| p.is_file())
                    .collect();
                // The newest package, if a store holds several.
                found.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
                if let Some(path) = found.pop() {
                    LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, LOAD_WITH_ALTERED_SEARCH_PATH).map(|_: HMODULE| ()).with_context(|| format!("loading {}", path.display()))?;
                    return Ok(path.display().to_string());
                }
            }
            anyhow::bail!("{LIBRARY} is neither on the search path nor in an NVIDIA driver package under {}", looked.join(" or "))
        }
    }

    pub fn open(gpu: &Gpu, input: &ID3D11Texture2D, s: &Settings, nvenc: NvencSettings) -> Result<Box<dyn FrameEncoder>> {
        let from = load()?;
        let codec_is_av1 = s.mode.codec == Codec::Av1;
        let is_444 = s.mode.chroma == Chroma::C444;
        let NvencSettings { tuning, dpb: (short_term, long_term) } = nvenc;
        let config = Config {
            codec: if codec_is_av1 { remoteman_encode::Codec::Av1 } else { remoteman_encode::Codec::Hevc },
            chroma444: is_444,
            width: s.width,
            height: s.height,
            fps: s.fps,
            bitrate: s.bitrate,
            preset: tuning.preset,
            long_term,
            short_term: Some(short_term),
            slices: if s.mode.codec == Codec::Hevc && is_444 { hevc444_slices() } else { 0 },
            split: tuning.split_mode,
        };
        // SAFETY: a live device with multithread protection on (`Gpu` sees to that) and a live
        // texture of that device; the pipeline keeps both for longer than the encoder.
        let mut encoder = unsafe { Encoder::new_d3d11_tuned(gpu.device.as_raw(), &config, s.hdr, s.light, &tuning) }?;
        let index = unsafe { encoder.add_texture(input.as_raw()) }.context("registering the picture's texture")?;
        anyhow::ensure!(index == 0, "the picture's texture became input {index}");
        tracing::debug!(
            library = %from,
            depth = encoder.depth(),
            engines = encoder.engines(),
            split = encoder.split(),
            preset = encoder.preset(),
            multi_pass = encoder.multi_pass(),
            spatial_aq = encoder.spatial_aq(),
            first_key_scale = encoder.first_key_scale(),
            short_term = encoder.short_term(),
            long_term = encoder.long_term(),
            "NVENC"
        );
        Ok(Box::new(encoder))
    }
}

/// How many slices NVENC cuts an HEVC 4:4:4 picture into: one, by default. More do not help the
/// viewer's CPU decode: measured with FFmpeg 9.0, its HEVC decoder only threads frames (and
/// wavefront rows, which NVENC cannot write), so 8 slices decode as slowly as one and cost 0.2 to
/// 0.4% more bytes. `REMOTEMAN_HEVC444_SLICES` sets a count to try.
fn hevc444_slices() -> u32 {
    std::env::var("REMOTEMAN_HEVC444_SLICES").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AV1: Mode = Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 };
    const HEVC444: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 };
    const HEVC: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 };
    const AV1_8: Mode = Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 };
    const HEVC_8: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };
    const INTEL: u32 = 0x8086;

    #[test]
    fn three_strips_where_they_were_measured_to_cost_little() {
        assert_eq!(split_for(u32::MAX, HEVC, 3840, 2160, false, 60), 3);
        assert_eq!(split_for(u32::MAX, HEVC, 2560, 1440, false, 60), 3);
        assert_eq!(split_for(u32::MAX, HEVC, 1920, 1080, false, 60), 3);
        assert_eq!(split_for(u32::MAX, AV1, 3840, 2160, false, 60), 3);
        assert_eq!(split_for(u32::MAX, AV1, 5120, 2880, false, 60), 3);
        // AV1 >= 1440p when gaming or high-refresh (>= 120 fps): three strips.
        assert_eq!(split_for(u32::MAX, AV1, 2560, 1440, true, 60), 3);
        assert_eq!(split_for(u32::MAX, AV1, 2560, 1440, false, 120), 3);
        assert_eq!(split_for(u32::MAX, AV1, 2560, 1440, false, 240), 3);
        assert_eq!(split_for(u32::MAX, AV1, 3440, 1440, true, 60), 3);
        assert_eq!(split_for(u32::MAX, AV1, 3440, 1440, false, 120), 3);
        // Non-gaming <= 60 Hz AV1 below 4K, 1080p AV1, and 4:4:4 at any size: as the driver likes.
        assert_eq!(split_for(u32::MAX, AV1, 2560, 1440, false, 60), 0);
        assert_eq!(split_for(u32::MAX, AV1, 3440, 1440, false, 60), 0);
        assert_eq!(split_for(u32::MAX, AV1, 1920, 1080, true, 120), 0);
        assert_eq!(split_for(u32::MAX, HEVC444, 3840, 2160, true, 120), 0);
        assert_eq!(split_for(u32::MAX, HEVC444, 2560, 1440, false, 60), 0);
        // What `--split-encode` said stands, whatever the picture.
        for said in [0, 1, 2, 3, 4] {
            assert_eq!(split_for(said, HEVC444, 3840, 2160, true, 120), said);
            assert_eq!(split_for(said, AV1, 1920, 1080, false, 60), said);
            assert_eq!(split_for(said, AV1, 2560, 1440, true, 240), said);
        }
    }

    #[test]
    fn amd_auto_tries_amf_then_d3d12_then_mf() {
        assert_eq!(
            plan(AUTO, AMD, false, false, &[AV1, HEVC444, HEVC]),
            vec![
                (AV1, Backend::Amf),
                (HEVC, Backend::Amf),
                (HEVC, Backend::D3D12),
                (AV1, Backend::Mf),
                (HEVC, Backend::Mf),
            ],
        );
    }

    #[test]
    fn amd_d3d12_prefers_d3d12_hevc_over_mf_av1() {
        assert_eq!(
            plan(D3D12, AMD, false, false, &[AV1, HEVC444, HEVC]),
            vec![(HEVC, Backend::D3D12), (AV1, Backend::Mf), (HEVC, Backend::Mf)],
        );
    }

    #[test]
    fn amd_with_d3d12_av1_tries_both_d3d12_codecs_before_mf() {
        assert_eq!(
            plan(D3D12, AMD, true, false, &[AV1, HEVC444, HEVC]),
            vec![(AV1, Backend::D3D12), (HEVC, Backend::D3D12), (AV1, Backend::Mf), (HEVC, Backend::Mf)],
        );
        assert_eq!(
            plan(AUTO, AMD, true, false, &[AV1, HEVC444, HEVC]),
            vec![
                (AV1, Backend::Amf),
                (HEVC, Backend::Amf),
                (AV1, Backend::D3D12),
                (HEVC, Backend::D3D12),
                (AV1, Backend::Mf),
                (HEVC, Backend::Mf),
            ],
        );
    }

    #[test]
    fn amd_av1_only_client_still_falls_back_to_mf() {
        assert_eq!(plan(D3D12, AMD, false, false, &[AV1]), vec![(AV1, Backend::Mf)]);
        assert_eq!(plan(AUTO, AMD, false, false, &[AV1]), vec![(AV1, Backend::Amf), (AV1, Backend::Mf)]);
    }

    #[test]
    fn explicit_amf_skips_444_and_keeps_hdr_ten_bit() {
        assert_eq!(
            plan(AMF, AMD, false, false, &[AV1, HEVC444, HEVC, AV1_8, HEVC_8]),
            vec![
                (AV1, Backend::Amf),
                (HEVC, Backend::Amf),
                (AV1_8, Backend::Amf),
                (HEVC_8, Backend::Amf),
            ],
        );
        assert_eq!(
            plan(AMF, AMD, false, true, &[AV1, HEVC444, HEVC, AV1_8, HEVC_8]),
            vec![(AV1, Backend::Amf), (HEVC, Backend::Amf)],
        );
    }

    #[test]
    fn amd_hdr_uses_amf_and_d3d12_only() {
        assert_eq!(plan(D3D12, AMD, false, true, &[AV1, HEVC444, HEVC]), vec![(HEVC, Backend::D3D12)]);
        assert_eq!(plan(D3D12, AMD, true, true, &[AV1, HEVC]), vec![(AV1, Backend::D3D12), (HEVC, Backend::D3D12)]);
        assert_eq!(
            plan(AUTO, AMD, false, true, &[AV1, HEVC444, HEVC]),
            vec![(AV1, Backend::Amf), (HEVC, Backend::Amf), (HEVC, Backend::D3D12)],
        );
    }

    #[test]
    fn explicit_mf_on_amd_stays_mf() {
        assert_eq!(plan(ANY_MAKERS, AMD, false, false, &[AV1, HEVC444, HEVC]), vec![(AV1, Backend::Mf), (HEVC, Backend::Mf)]);
    }

    #[test]
    fn intel_d3d12_keeps_mf_av1_first() {
        assert_eq!(
            plan(D3D12, INTEL, false, false, &[AV1, HEVC]),
            vec![(AV1, Backend::Mf), (HEVC, Backend::D3D12), (HEVC, Backend::Mf)],
        );
    }

    #[test]
    fn nvidia_auto_keeps_nvenc_first_per_mode() {
        assert_eq!(
            plan(AUTO, NVIDIA, false, false, &[AV1, HEVC444, HEVC]),
            vec![
                (AV1, Backend::Nvenc),
                (AV1, Backend::Mf),
                (HEVC444, Backend::Nvenc),
                (HEVC, Backend::Nvenc),
                (HEVC, Backend::Mf),
            ],
        );
    }

    #[test]
    fn desktop_rtt_jitter_does_not_reopen_nvenc() {
        let desktop = |rtt_us| NvencSettings::for_stream(HEVC444, 3440, 1440, 240, 150_000_000, WanContext { gaming: false, rtt_us });
        let opened = desktop(0);
        assert_eq!(opened.dpb, (4, 2));
        for rtt_us in [5_999, 6_000, 6_001, 5_800, 8_000, 32_000, 1_000] {
            let next = desktop(rtt_us);
            assert!(!opened.needs_reopen(&next));
            assert_eq!(next.tuning.vbv_fps, 60);
            assert!(next.tuning.allow_refine);
        }
    }

    #[test]
    fn only_a_real_dpb_change_requires_a_new_session() {
        for mode in [HEVC444, HEVC, AV1] {
            let settings = |gaming, rtt_us| NvencSettings::for_stream(mode, 2560, 1440, 120, 25_000_000, WanContext { gaming, rtt_us });
            for rtt_us in [0, 5_999, 6_000, 32_000] {
                assert_eq!(settings(false, rtt_us).dpb, (4, 2));
                assert_eq!(settings(true, rtt_us).dpb, (4, 3));
            }
        }
        let desktop = NvencSettings::for_stream(HEVC444, 2560, 1440, 120, 25_000_000, WanContext::default());
        let gaming = NvencSettings::for_stream(HEVC444, 2560, 1440, 120, 25_000_000, WanContext { gaming: true, rtt_us: 0 });
        assert!(desktop.needs_reopen(&gaming));
        assert!(gaming.needs_reopen(&desktop));
        assert!(desktop.needs_reopen(&NvencSettings { dpb: (3, 2), ..desktop }));
    }

    #[test]
    fn ultrawide_gaming_switch_updates_live_in_both_directions() {
        let settings = |gaming| NvencSettings::for_stream(HEVC444, 3440, 1440, 240, 25_000_000, WanContext { gaming, rtt_us: 32_000 });
        let mut active = settings(false);
        for gaming in [true, false] {
            let next = settings(gaming);
            assert!(!active.needs_reopen(&next));
            active.update_live(&next, false, |live| {
                assert_eq!(live.vbv_fps, if gaming { 240 } else { 60 });
                assert_eq!(live.first_key_scale, next.tuning.first_key_scale);
                Ok(())
            }).unwrap();
            assert_eq!(active, next);
            active.update_live(&next, false, |_| panic!("already applied")).unwrap();
        }
    }

    #[test]
    fn live_updates_preserve_pending_init_changes_and_retry_declined_values() {
        let mut active = NvencSettings::for_stream(HEVC, 1920, 1080, 120, 150_000_000, WanContext::default());
        let opened = active;
        let mut next = active;
        next.tuning.multi_pass ^= 1;
        next.tuning.vbv_fps = 120;
        next.tuning.first_key_scale = 2;
        next.tuning.spatial_aq = true;
        next.tuning.aq_strength = 5;
        next.tuning.allow_refine = false;
        assert!(active.needs_reopen(&next));
        assert!(active.update_live(&next, false, |_| anyhow::bail!("declined")).is_err());
        assert_eq!(active.tuning.vbv_fps, opened.tuning.vbv_fps);
        assert!(!active.tuning.allow_refine);
        let mut restored = active;
        let mut sent = false;
        restored.update_live(&opened, true, |live| {
            assert_eq!(live, &opened.tuning);
            sent = true;
            Ok(())
        }).unwrap();
        assert!(sent);
        active.update_live(&next, true, |_| Ok(())).unwrap();
        assert_eq!(active.tuning, WanEncodeTuning { multi_pass: opened.tuning.multi_pass, ..next.tuning });
        assert!(active.needs_reopen(&next));
    }

    #[test]
    fn wan_gaming_tuning_applies_quality_vbv_and_respects_split_override() {
        let t_wan = tuning_for_split(u32::MAX, HEVC, 2560, 1440, 60, 25_000_000, WanContext { gaming: true, rtt_us: 32_000 });
        assert_eq!(t_wan.preset, 3);
        assert_eq!(t_wan.multi_pass, 0);
        assert!(t_wan.spatial_aq);
        assert_eq!(t_wan.aq_strength, 5);
        assert_eq!(t_wan.split_mode, 3);
        assert!(t_wan.bitstream_restriction_vui);
        assert_eq!(t_wan.vbv_fps, 60);
        assert_eq!(t_wan.first_key_scale, 2);
        assert!(!t_wan.allow_refine);

        let t_4k = tuning_for_split(u32::MAX, HEVC, 3840, 2160, 120, 40_000_000, WanContext { gaming: true, rtt_us: 20_000 });
        assert_eq!(t_4k.preset, 2);
        assert_eq!(t_4k.multi_pass, 0);
        assert_eq!(t_4k.aq_strength, 5);
        assert_eq!(t_4k.vbv_fps, 120);

        let t_wan_desktop = tuning_for_split(u32::MAX, HEVC, 2560, 1440, 60, 25_000_000, WanContext { gaming: false, rtt_us: 32_000 });
        assert_eq!(t_wan_desktop.preset, 4);
        assert_eq!(t_wan_desktop.multi_pass, 1);
        assert!(t_wan_desktop.spatial_aq);
        assert_eq!(t_wan_desktop.aq_strength, 7);
        assert_eq!(t_wan_desktop.vbv_fps, 60);
        assert!(t_wan_desktop.allow_refine);

        let t_lan = tuning_for_split(u32::MAX, HEVC, 2560, 1440, 120, 150_000_000, WanContext { gaming: false, rtt_us: 1_000 });
        assert_eq!(t_lan.preset, 1);
        assert_eq!(t_lan.multi_pass, 0);
        assert!(!t_lan.spatial_aq);
        assert_eq!(t_lan.first_key_scale, 4);
        assert_eq!(t_lan.vbv_fps, 60);
        assert!(t_lan.allow_refine);

        let t_override = tuning_for_split(0, HEVC, 2560, 1440, 60, 25_000_000, WanContext { gaming: true, rtt_us: 32_000 });
        assert_eq!(t_override.split_mode, 0);
        assert_eq!(t_override.depth, 10);

        let t_hevc8 = tuning_for_split(u32::MAX, HEVC_8, 2560, 1440, 120, 25_000_000, WanContext { gaming: true, rtt_us: 20_000 });
        assert_eq!(t_hevc8.depth, 8);
        assert_eq!(t_hevc8.split_mode, 3);
        assert_eq!(t_hevc8.preset, 2);
        assert_eq!(t_hevc8.multi_pass, 0);

        let t_av1_8 = tuning_for_split(u32::MAX, AV1_8, 1920, 1080, 120, 20_000_000, WanContext { gaming: true, rtt_us: 20_000 });
        assert_eq!(t_av1_8.depth, 8);
        assert_eq!(t_av1_8.split_mode, 0);
        assert_eq!(t_av1_8.preset, 2);
        assert_eq!(t_av1_8.multi_pass, 0);

        let t_av1_1440_game = tuning_for_split(u32::MAX, AV1_8, 2560, 1440, 60, 30_000_000, WanContext { gaming: true, rtt_us: 20_000 });
        assert_eq!(t_av1_1440_game.depth, 8);
        assert_eq!(t_av1_1440_game.split_mode, 3);
        let t_av1_1440_lan_hi = tuning_for_split(u32::MAX, AV1, 2560, 1440, 240, 50_000_000, WanContext { gaming: false, rtt_us: 500 });
        assert_eq!(t_av1_1440_lan_hi.split_mode, 3);
        assert_eq!(t_av1_1440_lan_hi.multi_pass, 0);
        let t_av1_1440_desk_60 = tuning_for_split(u32::MAX, AV1, 2560, 1440, 60, 30_000_000, WanContext { gaming: false, rtt_us: 500 });
        assert_eq!(t_av1_1440_desk_60.split_mode, 0);
        assert_eq!(t_av1_1440_desk_60.multi_pass, 1);
    }

    #[test]
    fn eight_bit_sdr_negotiates_when_client_prefers_it_and_hdr_forces_ten_bit() {
        let gaming_sdr = [HEVC_8, AV1_8, AV1, HEVC];
        // NVIDIA AUTO: tries 8-bit HEVC NVENC first in SDR.
        assert_eq!(
            plan(AUTO, NVIDIA, false, false, &gaming_sdr),
            vec![
                (HEVC_8, Backend::Nvenc),
                (HEVC_8, Backend::Mf),
                (AV1_8, Backend::Nvenc),
                (AV1_8, Backend::Mf),
                (AV1, Backend::Nvenc),
                (AV1, Backend::Mf),
                (HEVC, Backend::Nvenc),
                (HEVC, Backend::Mf),
            ],
        );
        // AMD AUTO without --d3d12-av1: tries AMF first across all offered modes, then D3D12 HEVC, then MF.
        assert_eq!(
            plan(AUTO, AMD, false, false, &gaming_sdr),
            vec![
                (HEVC_8, Backend::Amf),
                (AV1_8, Backend::Amf),
                (AV1, Backend::Amf),
                (HEVC, Backend::Amf),
                (HEVC_8, Backend::D3D12),
                (HEVC, Backend::D3D12),
                (HEVC_8, Backend::Mf),
                (AV1_8, Backend::Mf),
                (AV1, Backend::Mf),
                (HEVC, Backend::Mf),
            ],
        );
        // AMD AUTO with --d3d12-av1: tries AMF first, then D3D12 HEVC/AV1, then MF.
        assert_eq!(
            plan(AUTO, AMD, true, false, &gaming_sdr),
            vec![
                (HEVC_8, Backend::Amf),
                (AV1_8, Backend::Amf),
                (AV1, Backend::Amf),
                (HEVC, Backend::Amf),
                (HEVC_8, Backend::D3D12),
                (AV1_8, Backend::D3D12),
                (AV1, Backend::D3D12),
                (HEVC, Backend::D3D12),
                (HEVC_8, Backend::Mf),
                (AV1_8, Backend::Mf),
                (AV1, Backend::Mf),
                (HEVC, Backend::Mf),
            ],
        );
        // Intel D3D12: tries D3D12 8-bit HEVC first, with MF fallback.
        assert_eq!(
            plan(D3D12, INTEL, false, false, &[HEVC_8, AV1_8, HEVC]),
            vec![
                (HEVC_8, Backend::D3D12),
                (HEVC_8, Backend::Mf),
                (AV1_8, Backend::Mf),
                (HEVC, Backend::D3D12),
                (HEVC, Backend::Mf),
            ],
        );
        // Legacy viewer offering 10-bit first still negotiates 10-bit first.
        assert_eq!(
            plan(AUTO, NVIDIA, false, false, &[AV1, HEVC, AV1_8, HEVC_8])[0],
            (AV1, Backend::Nvenc),
        );
        // HDR ALWAYS strips 8-bit modes across every vendor and backend override.
        assert_eq!(
            plan(AUTO, NVIDIA, false, true, &gaming_sdr),
            vec![(AV1, Backend::Nvenc), (HEVC, Backend::Nvenc)],
        );
        assert_eq!(
            plan(NVENC, NVIDIA, false, true, &gaming_sdr),
            vec![(AV1, Backend::Nvenc), (HEVC, Backend::Nvenc)],
        );
        assert_eq!(
            plan(AUTO, AMD, false, true, &gaming_sdr),
            vec![(AV1, Backend::Amf), (HEVC, Backend::Amf), (HEVC, Backend::D3D12)],
        );
        assert_eq!(
            plan(AUTO, AMD, true, true, &gaming_sdr),
            vec![(AV1, Backend::Amf), (HEVC, Backend::Amf), (AV1, Backend::D3D12), (HEVC, Backend::D3D12)],
        );
        assert_eq!(
            plan(D3D12, INTEL, true, true, &gaming_sdr),
            vec![(AV1, Backend::D3D12), (HEVC, Backend::D3D12)],
        );
        // HDR with only 8-bit modes offered produces no plan.
        assert!(plan(AUTO, NVIDIA, false, true, &[HEVC_8, AV1_8]).is_empty());
        assert!(plan(AUTO, AMD, true, true, &[HEVC_8, AV1_8]).is_empty());
    }
}
