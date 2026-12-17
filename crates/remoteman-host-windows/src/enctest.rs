//! Tests of the conversion and the encoder together, on a synthetic picture: no capture, no display
//! driver. They need an NVIDIA GPU with NVENC and say so and pass where there is none.
//!
//! The picture is a PQ (HDR10) R10G10B10A2 surface of colour bars and a grey ramp, which is what the
//! driver's texture holds on an HDR monitor, put through the real converter and encoder. Set
//! `REMOTEMAN_TEST_OUT` to a directory to keep the bitstreams (`hevc420.h265`, `hevc444.h265`,
//! `av1.obu`) for `ffprobe`; without it they are written to the temp directory and removed.

use anyhow::{Context, Result};
use remoteman_core::{Chroma, Codec, Mode};
use remoteman_encode::{How, HdrLight};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11ShaderResourceView};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

use crate::capture::Gpu;
use crate::convert::{Converter, Input, Output};
use crate::encode::{self, Settings};

const W: u32 = 1280;
const H: u32 = 720;
const WHITE: f32 = 203.0;

pub(crate) fn nvidia() -> Option<Gpu> {
    // `REMOTEMAN_TEST_SPLIT=N`: these tests with NVENC's split encoding that way (`encode::SPLIT`).
    if let Some(split) = std::env::var("REMOTEMAN_TEST_SPLIT").ok().and_then(|v| v.parse().ok()) {
        crate::encode::SPLIT.store(split, std::sync::atomic::Ordering::Relaxed);
    }
    let _ = HMODULE::default();
    // SAFETY: plain DXGI enumeration.
    let luid = unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut i = 0;
        loop {
            let a = factory.EnumAdapters1(i).ok()?;
            let d = a.GetDesc1().ok()?;
            if d.VendorId == 0x10de {
                break (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart);
            }
            i += 1;
        }
    };
    let gpu = Gpu::on_adapter(luid).ok()?;
    encode::library().ok()?;
    Some(gpu)
}

/// PQ code (0..1) for a luminance in nits.
fn pq(nits: f32) -> f32 {
    let y = (nits / 10000.0).powf(0.1593017578125);
    ((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y)).powf(78.84375)
}

/// The test picture's R'G'B' (PQ-coded, BT.2020) at a pixel, and the same for the check afterwards.
pub fn bar(x: u32, y: u32) -> [f32; 3] {
    let col = x * 8 / W;
    if y < H / 2 {
        // Colour bars at 203 nits (SDR white) and 1000 nits.
        let level = if (y / 90) % 2 == 0 { 203.0 } else { 1000.0 };
        let c = [[1.0, 1.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]][col as usize];
        [pq(c[0] * level), pq(c[1] * level), pq(c[2] * level)]
    } else {
        // A ramp from black to 1000 nits (linear in light), grey.
        let v = pq(1000.0 * (x as f32 / (W - 1) as f32));
        [v, v, v]
    }
}

fn source(gpu: &Gpu) -> Result<ID3D11ShaderResourceView> {
    let mut data = vec![0u32; (W * H) as usize];
    for y in 0..H {
        for x in 0..W {
            let [r, g, b] = bar(x, y).map(|v| (v * 1023.0 + 0.5) as u32);
            data[(y * W + x) as usize] = r | g << 10 | b << 20 | 3 << 30;
        }
    }
    let desc = D3D11_TEXTURE2D_DESC { Width: W, Height: H, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_R10G10B10A2_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as *const _, SysMemPitch: W * 4, SysMemSlicePitch: 0 };
    // SAFETY: the pixels live through the call.
    unsafe {
        let mut texture = None;
        gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut texture))?;
        let mut view = None;
        gpu.device.CreateShaderResourceView(&texture.context("no texture")?, None, Some(&mut view))?;
        view.context("no view")
    }
}

/// How many mastering display and content light level messages a stream has: HEVC's prefix SEI
/// messages of payload types 137 and 144, AV1's metadata OBUs of types 2 and 1.
fn count_light(stream: &[u8], av1: bool) -> (u32, u32) {
    let (mut mastering, mut light) = (0, 0);
    if av1 {
        let mut i = 0;
        while i < stream.len() {
            let (kind, ext) = ((stream[i] >> 3) & 15, (stream[i] >> 2) & 1);
            let (mut j, mut size, mut shift) = (i + 1 + ext as usize, 0usize, 0);
            loop {
                let byte = stream[j];
                j += 1;
                size |= ((byte & 127) as usize) << shift;
                shift += 7;
                if byte & 128 == 0 {
                    break;
                }
            }
            if kind == 5 {
                match stream[j] {
                    2 => mastering += 1,
                    1 => light += 1,
                    _ => {}
                }
            }
            i = j + size;
        }
    } else {
        // Annex B: start codes 00 00 01; a prefix SEI NAL (type 39) holds payload type, size, payload.
        let mut i = 0;
        while i + 6 < stream.len() {
            if stream[i..i + 3] == [0, 0, 1] && (stream[i + 3] >> 1) & 63 == 39 {
                match stream[i + 5] {
                    137 => mastering += 1,
                    144 => light += 1,
                    _ => {}
                }
                i += 5;
            }
            i += 1;
        }
    }
    (mastering, light)
}

/// Encode six frames (a keyframe, four more, another keyframe) in `mode`, as HDR with `light`,
/// into `path`; returns the number of bytes.
fn run(gpu: &Gpu, mode: Mode, hdr: bool, light: Option<HdrLight>, path: &std::path::Path) -> Result<usize> {
    let view = source(gpu)?;
    let output = if hdr { Output::Pq { sdr_white: WHITE } } else { Output::Sdr };
    let converter = Converter::new(gpu, W, H, Input::Pq { white: WHITE }, output, mode.chroma == Chroma::C444)?;
    let mut encoder = encode::open(gpu, &converter.output, &Settings { mode, width: W, height: H, fps: 60, bitrate: 20_000_000, hdr, light })?;
    let mut out = Vec::new();
    for n in 0..6u64 {
        converter.convert(gpu, &view);
        let made = encoder.encode_how(0, n, How { idr: n == 5, ..Default::default() })?;
        anyhow::ensure!(made.key == (n == 0 || n == 5), "frame {n}: keyframe {}", made.key);
        out.extend_from_slice(made.data);
    }
    std::fs::write(path, &out)?;
    // Two keyframes, so two of each message; none for an HDR stream told nothing, or an SDR one.
    let expected = if hdr && light.is_some() { (2, 2) } else { (0, 0) };
    anyhow::ensure!(count_light(&out, mode.codec == Codec::Av1) == expected, "mastering display and light level messages: {:?}, expected {expected:?}", count_light(&out, mode.codec == Codec::Av1));
    Ok(out.len())
}

fn out_dir() -> (std::path::PathBuf, bool) {
    match std::env::var_os("REMOTEMAN_TEST_OUT") {
        Some(d) => (d.into(), true),
        None => (std::env::temp_dir().join(format!("remoteman-enctest-{}", std::process::id())), false),
    }
}

/// HEVC 4:2:0, HEVC 4:4:4 and AV1, all BT.2020 PQ with the light metadata.
#[test]
fn hdr_streams() {
    let Some(gpu) = nvidia() else {
        eprintln!("no NVIDIA GPU with NVENC here: skipped");
        return;
    };
    let (dir, keep) = out_dir();
    std::fs::create_dir_all(&dir).unwrap();
    // The values of a monitor with a 1000-nit peak, as the host would take them.
    let light = HdrLight { peak: 1000.0, min: 0.0001, max_cll: 1000, max_fall: 203 };
    let hevc = |chroma| Mode { codec: Codec::Hevc, chroma, depth: 10 };
    let cases = [("hevc420.h265", hevc(Chroma::C420)), ("hevc444.h265", hevc(Chroma::C444)), ("av1.obu", Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 })];
    for (name, mode) in cases {
        let n = run(&gpu, mode, true, Some(light), &dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        eprintln!("{name}: {n} bytes");
        assert!(n > 1000);
    }
    // Without the light (or in SDR) there are no such messages.
    run(&gpu, hevc(Chroma::C420), true, None, &dir.join("none.h265")).unwrap();
    run(&gpu, hevc(Chroma::C444), false, None, &dir.join("sdr444.h265")).unwrap();
    if !keep {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Dense small black-on-white detail like text: 6x10 pixel cells of one-pixel strokes picked by a
/// hash, the whole thing shifted `dy` rows (a scroll).
fn text_like(x: u32, y: u32, dy: u32) -> bool {
    let y = y + dy;
    let (cx, cy, px, py) = (x / 6, y / 10, x % 6, y % 10);
    // A text line has a gap between lines and a margin at the cell's right.
    if px == 5 || py >= 8 {
        return false;
    }
    let mut h = (cx.wrapping_mul(0x9E37_79B1) ^ cy.wrapping_mul(0x85EB_CA77)).wrapping_add(0x1234_5678);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    // A glyph: some of its rows and columns drawn.
    let row = (h >> py) & 1 == 1 && (h >> 20) & 3 != 0;
    let col = (h >> (8 + px)) & 1 == 1;
    row || col && py % 2 == 0
}

fn text_source(gpu: &Gpu, dy: u32) -> Result<ID3D11ShaderResourceView> {
    let on = (pq(WHITE) * 1023.0 + 0.5) as u32;
    let mut data = vec![0u32; (W * H) as usize];
    for y in 0..H {
        for x in 0..W {
            // Black text on white.
            let v = if text_like(x, y, dy) { 0 } else { on };
            data[(y * W + x) as usize] = v | v << 10 | v << 20 | 3 << 30;
        }
    }
    let desc = D3D11_TEXTURE2D_DESC { Width: W, Height: H, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_R10G10B10A2_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as *const _, SysMemPitch: W * 4, SysMemSlicePitch: 0 };
    // SAFETY: the pixels live through the call.
    unsafe {
        let mut texture = None;
        gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut texture))?;
        let mut view = None;
        gpu.device.CreateShaderResourceView(&texture.context("no texture")?, None, Some(&mut view))?;
        view.context("no view")
    }
}

/// Static refinement on NVENC: some frames of a scroll, the picture still for a few frames, the
/// refining frame, and one ordinary frame after; each decoded by ffmpeg (if `REMOTEMAN_FFMPEG` or
/// C:\ffmpeg\bin\ffmpeg.exe is there) and its luma compared with the still picture's. The
/// refining frame must be a P-frame and bigger than the ordinary ones, and the rate must be back
/// for the frame after it.
#[test]
fn refine_still_picture() {
    let Some(gpu) = nvidia() else {
        eprintln!("no NVIDIA GPU with NVENC here: skipped");
        return;
    };
    let mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 };
    let converter = Converter::new(&gpu, W, H, Input::Pq { white: WHITE }, Output::Sdr, false).unwrap();
    let mut encoder = encode::open(&gpu, &converter.output, &Settings { mode, width: W, height: H, fps: 60, bitrate: 3_000_000, hdr: false, light: None }).unwrap();
    // Three rows of scroll per frame for six frames, then the still picture (dy = 18).
    let frames: Vec<u32> = vec![0, 3, 6, 9, 12, 15, 18, 18, 18, 18];
    let refine_at = 9;
    let mut out = Vec::new();
    let mut sizes = Vec::new();
    let mut last_view = None;
    for (n, dy) in frames.iter().enumerate() {
        let view = text_source(&gpu, *dy).unwrap();
        converter.convert(&gpu, &view);
        let how = How::default();
        let made = if n == refine_at { encoder.encode_refined(0, n as u64, how, 8, std::env::var("REMOTEMAN_REFINE_QP").ok().and_then(|v| v.parse().ok()).unwrap_or(24)) } else { encoder.encode_how(0, n as u64, how) }.unwrap();
        assert_eq!(made.key, n == 0, "frame {n}: keyframe {}", made.key);
        sizes.push((made.data.len(), made.qp));
        out.extend_from_slice(made.data);
        last_view = Some(view);
    }
    // One ordinary frame after the refining one.
    converter.convert(&gpu, last_view.as_ref().unwrap());
    let made = encoder.encode_how(0, frames.len() as u64, How::default()).unwrap();
    sizes.push((made.data.len(), made.qp));
    out.extend_from_slice(made.data);
    eprintln!("frame sizes (bytes, qp): {sizes:?}");

    let ffmpeg = std::env::var_os("REMOTEMAN_FFMPEG").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\ffmpeg\\bin\\ffmpeg.exe".into());
    if !ffmpeg.is_file() {
        eprintln!("no ffmpeg: decoding skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("remoteman-refine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (stream, raw) = (dir.join("s.h265"), dir.join("s.yuv"));
    std::fs::write(&stream, &out).unwrap();
    let ok = std::process::Command::new(&ffmpeg).args(["-v", "error", "-y", "-i"]).arg(&stream).args(["-pix_fmt", "yuv420p10le", "-f", "rawvideo"]).arg(&raw).status().unwrap().success();
    assert!(ok, "ffmpeg failed");
    let yuv = std::fs::read(&raw).unwrap();
    let frame_bytes = (W * H * 3) as usize; // 4:2:0 at two bytes a sample
    assert_eq!(yuv.len(), frame_bytes * sizes.len(), "decoded frame count");
    let psnr = |n: usize| {
        let mut se = 0f64;
        for y in 0..H {
            for x in 0..W {
                let i = n * frame_bytes + 2 * (y * W + x) as usize;
                let v = u16::from_le_bytes([yuv[i], yuv[i + 1]]) as f64;
                let got = ((v - 64.0) / 876.0).clamp(0.0, 1.0);
                // White is 1.0, text black 0.0.
                let want = if text_like(x, y, 18) { 0.0 } else { 1.0 };
                se += (got - want) * (got - want);
            }
        }
        10.0 * (1.0 / (se / (W * H) as f64).max(1e-12)).log10()
    };
    let p: Vec<f64> = (6..sizes.len()).map(psnr).collect();
    eprintln!("PSNR of the still picture, frames 6..: {:?}", p.iter().map(|v| format!("{v:.2}")).collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(sizes[refine_at].0 > sizes[refine_at - 1].0 * 2, "the refining frame is not bigger");
    assert!(p[refine_at - 6] > p[refine_at - 6 - 1] + 1.0, "the refining frame is not finer");
    // The ordinary frame after it keeps the quality and is small again.
    assert!(p[refine_at - 6 + 1] >= p[refine_at - 6 - 1], "the frame after lost the quality");
    assert!(sizes[refine_at + 1].0 < sizes[refine_at].0, "the rate did not come back");
    // And the rate control is CBR again, not constant QP: a scroll frame after it is back at the
    // usual size, not at the refining one's.
    converter.convert(&gpu, &text_source(&gpu, 21).unwrap());
    let after = encoder.encode_how(0, 99, How::default()).unwrap();
    assert!(after.data.len() < sizes[refine_at].0 / 3, "still constant-QP after the refining frame: {} bytes", after.data.len());
}

/// Not a check: writes HEVC 4:4:4 10-bit clips of busy synthetic content (text-like detail
/// scrolling over a gradient) for decode timing, as `REMOTEMAN_CLIP_DIR/<w>x<h>-s<slices>.rm`,
/// each frame as a u32 length then its bytes. Set `REMOTEMAN_CLIP_DIR`; 1920x1080 and 3840x2160 at
/// the slice count of `REMOTEMAN_HEVC444_SLICES` (default 1). Run it once per slice setting.
#[test]
fn write_clips() {
    let Some(dir) = std::env::var_os("REMOTEMAN_CLIP_DIR").map(std::path::PathBuf::from) else {
        return;
    };
    let Some(gpu) = nvidia() else {
        eprintln!("no NVIDIA GPU with NVENC here: skipped");
        return;
    };
    let slices = std::env::var("REMOTEMAN_HEVC444_SLICES").unwrap_or_else(|_| "1".into());
    let mode = Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 };
    for (w, h) in [(1920u32, 1080u32), (3840, 2160)] {
        let mut data = vec![0u32; (w * h) as usize];
        let mut view_at = |dy: u32| {
            for y in 0..h {
                for x in 0..w {
                    let g = (pq(1000.0 * (x as f32 / w as f32)) * 700.0) as u32;
                    let v = if text_like(x, y, dy) { 0 } else { (pq(WHITE) * 1023.0) as u32 - (g * y / h) / 4 };
                    let c = if (x / 64 + y / 64) % 5 == 0 { v / 2 } else { v };
                    data[(y * w + x) as usize] = v | c << 10 | (v ^ (x & 31)) << 20 | 3 << 30;
                }
            }
            let desc = D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_R10G10B10A2_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as *const _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
            // SAFETY: the pixels live through the call.
            unsafe {
                let mut texture = None;
                gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut texture)).unwrap();
                let mut view = None;
                gpu.device.CreateShaderResourceView(&texture.unwrap(), None, Some(&mut view)).unwrap();
                view.unwrap()
            }
        };
        let converter = Converter::new(&gpu, w, h, Input::Pq { white: WHITE }, Output::Sdr, true).unwrap();
        let mut encoder = encode::open(&gpu, &converter.output, &Settings { mode, width: w, height: h, fps: 60, bitrate: 60_000_000, hdr: false, light: None }).unwrap();
        let mut out = Vec::new();
        let mut total = 0;
        for n in 0..60u64 {
            let view = view_at(n as u32 * 3);
            converter.convert(&gpu, &view);
            let made = encoder.encode_how(0, n, How::default()).unwrap();
            out.extend_from_slice(&(made.data.len() as u32).to_le_bytes());
            out.extend_from_slice(made.data);
            total += made.data.len();
        }
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{w}x{h}-s{slices}.rm")), &out).unwrap();
        eprintln!("CLIP {w}x{h} slices {slices}: {total} bytes over 60 frames");
    }
}

/// Measure bare-metal convert + encode latency on every hardware GPU (NVIDIA NVENC & AMD D3D12)
/// across gaming resolutions, codecs, and SDR/HDR without touching any display or window.
#[test]
#[ignore]
fn bench_gpu_pipeline() {
    use std::time::Instant;
    use windows::Win32::Graphics::Direct3D11::{D3D11_QUERY_DESC, D3D11_QUERY_EVENT};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT};

    // First dump DXGI enumeration order, VRAM, and attached outputs.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
        let mut i = 0u32;
        while let Ok(a) = factory.EnumAdapters1(i) {
            let d = a.GetDesc1().unwrap();
            let name = String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_owned();
            let mut outputs = Vec::new();
            let mut j = 0u32;
            while let Ok(o) = a.EnumOutputs(j) {
                if let Ok(od) = o.GetDesc() {
                    outputs.push(String::from_utf16_lossy(&od.DeviceName).trim_end_matches('\0').to_owned());
                }
                j += 1;
            }
            eprintln!("DXGI[{i}]: {name} vendor={:#06x} vram={} MiB luid={:08x}:{:08x} outputs={outputs:?}",
                d.VendorId, d.DedicatedVideoMemory / (1024 * 1024), d.AdapterLuid.HighPart, d.AdapterLuid.LowPart);
            i += 1;
        }
    }

    let pct = |sorted: &[f64], p: f64| -> f64 {
        if sorted.is_empty() { 0.0 } else { sorted[((sorted.len() - 1) as f64 * p) as usize] }
    };

    // `REMOTEMAN_BENCH_NOISE=AMPLITUDE` (1..255): pictures of noise, a new one each frame, so
    // frames are as large as the bitrate lets them be; without it flat bands, which cost almost
    // no bits. `REMOTEMAN_BENCH_CASES=WxH:av1|hevc|h444:MBIT:FPS,...`: those in place of the table.
    // `REMOTEMAN_BENCH_SPLIT=N`: NVENC's split encoding, as `--split-encode` counts it (0 the driver's choice, 1 none).
    if let Some(split) = std::env::var("REMOTEMAN_BENCH_SPLIT").ok().and_then(|v| v.parse().ok()) {
        crate::encode::SPLIT.store(split, std::sync::atomic::Ordering::Relaxed);
    }
    let noise: u32 = std::env::var("REMOTEMAN_BENCH_NOISE").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let bitrate = std::cell::Cell::new(150_000_000u32);
    let bench_one = |gpu: &Gpu, label: &str, mode: Mode, w: u32, h: u32, hdr: bool, fps: u32| {
        let (fmt, input, output) = if hdr {
            (DXGI_FORMAT_R16G16B16A16_FLOAT, Input::Linear { white: 3.0 }, Output::Pq { sdr_white: 203.0 })
        } else {
            (DXGI_FORMAT_B8G8R8A8_UNORM, Input::Encoded, Output::Sdr)
        };
        let bpp = if hdr { 8usize } else { 4usize };
        let mut views = Vec::new();
        let mut seed = 0x9e3779b97f4a7c15u64;
        for f in 0..if noise > 0 && !hdr { 8u32 } else { 4 } {
            let mut raw = vec![0u8; (w as usize) * (h as usize) * bpp];
            for y in 0..h as usize {
                let val = (((y + f as usize * 31) * 5) & 0xff) as u8;
                let row = &mut raw[y * w as usize * bpp..(y + 1) * w as usize * bpp];
                row.fill(val);
                if noise > 0 && !hdr {
                    for px in row.iter_mut() {
                        seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
                        *px = (128 + ((seed >> 32) as u32 % (2 * noise.min(127) + 1)) as i32 - noise.min(127) as i32) as u8;
                    }
                }
            }
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: raw.as_ptr() as *const _, SysMemPitch: w * bpp as u32, SysMemSlicePitch: 0 };
            unsafe {
                let mut tex = None;
                gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex)).unwrap();
                let mut srv = None;
                gpu.device.CreateShaderResourceView(&tex.unwrap(), None, Some(&mut srv)).unwrap();
                views.push(srv.unwrap());
            }
        }
        let converter = match Converter::new(gpu, w, h, input, output, mode.chroma == Chroma::C444) {
            Ok(c) => c,
            Err(e) => { eprintln!("{label}: converter failed: {e:#}"); return; }
        };
        let mut encoder = match encode::open(gpu, &converter.output, &Settings { mode, width: w, height: h, fps, bitrate: bitrate.get(), hdr, light: None }) {
            Ok(e) => e,
            Err(e) => { eprintln!("{label}: encoder failed: {e:#}"); return; }
        };
        let q = unsafe {
            let mut q = None;
            gpu.device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut q)).unwrap();
            q.unwrap()
        };

        // Measure convert-only GPU time (with event query) first
        let mut conv_gpu = Vec::new();
        for n in 0..80usize {
            let t0 = Instant::now();
            converter.convert(gpu, &views[n % views.len()]);
            unsafe {
                gpu.context.End(&q);
                gpu.context.Flush();
                let mut done: u32 = 0;
                while gpu.context.GetData(&q, Some(&mut done as *mut _ as *mut _), 4, 0).is_err() || done == 0 {
                    std::hint::spin_loop();
                }
            }
            if n >= 15 { conv_gpu.push(t0.elapsed().as_secs_f64() * 1000.0); }
        }
        conv_gpu.sort_by(f64::total_cmp);

        // Measure pipelined convert + Flush + encode_how (exact host pipeline path)
        let mut submit_ms = Vec::new();
        let mut enc_ms = Vec::new();
        let mut tot_ms = Vec::new();
        let (mut bytes, mut qp) = (0usize, 0usize);
        // `REMOTEMAN_BENCH_PACE=1`: a frame every 1/fps seconds, as a stream has them, with the
        // GPU left alone in between; without it one after another.
        let pace = std::env::var("REMOTEMAN_BENCH_PACE").is_ok_and(|v| v == "1");
        let began = Instant::now();
        for n in 0..if pace { 360u64 } else { 120 } {
            if pace {
                let due = began + std::time::Duration::from_secs_f64(n as f64 / fps as f64);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
            }
            let t0 = Instant::now();
            converter.convert(gpu, &views[(n as usize) % views.len()]);
            unsafe { gpu.context.Flush(); }
            let t1 = Instant::now();
            let made = encoder.encode_how(0, n, How { idr: n == 0, first: n == 0, ..How::default() }).unwrap();
            let t2 = Instant::now();
            if n >= 20 {
                bytes += made.data.len();
                qp += made.qp as usize;
                submit_ms.push((t1 - t0).as_secs_f64() * 1000.0);
                enc_ms.push((t2 - t1).as_secs_f64() * 1000.0);
                tot_ms.push((t2 - t0).as_secs_f64() * 1000.0);
            }
        }
        submit_ms.sort_by(f64::total_cmp);
        enc_ms.sort_by(f64::total_cmp);
        tot_ms.sort_by(f64::total_cmp);
        eprintln!(
            "{label:<36} | conv_gpu p50={:5.2} p99={:5.2} | submit={:4.2} | enc p50={:5.2} p99={:5.2} | total p50={:5.2} p99={:5.2} ms | {:4} KB a frame, quantiser {:.1}",
            pct(&conv_gpu, 0.5), pct(&conv_gpu, 0.99),
            pct(&submit_ms, 0.5),
            pct(&enc_ms, 0.5), pct(&enc_ms, 0.99),
            pct(&tot_ms, 0.5), pct(&tot_ms, 0.99),
            bytes / tot_ms.len().max(1) / 1000,
            qp as f64 / tot_ms.len().max(1) as f64,
        );
    };

    if let Ok(cases) = std::env::var("REMOTEMAN_BENCH_CASES") {
        let gpu = nvidia().expect("an NVIDIA GPU with NVENC");
        for case in cases.split(',') {
            let part: Vec<&str> = case.split(':').collect();
            let (w, h) = part[0].split_once('x').expect("WxH");
            let mode = match part[1] {
                "av1" => Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
                "hevc" => Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
                "h444" => Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
                other => panic!("codec {other}"),
            };
            bitrate.set(part[2].parse::<u32>().expect("Mbit/s") * 1_000_000);
            bench_one(&gpu, &format!("{case}"), mode, w.parse().unwrap(), h.parse().unwrap(), false, part[3].parse().expect("fps"));
        }
        return;
    }

    if let Some(gpu) = nvidia() {
        eprintln!("=== NVIDIA ({}) ===", gpu.adapter);
        let av1 = Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 };
        let hevc = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 };
        let h444 = Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 };
        for (name, w, h) in [("1080p", 1920, 1080), ("1440p", 2560, 1440), ("3024x1986", 3024, 1986), ("4K", 3840, 2160)] {
            bench_one(&gpu, &format!("NV {name} AV1 SDR @120"), av1, w, h, false, 120);
            bench_one(&gpu, &format!("NV {name} AV1 HDR @120"), av1, w, h, true, 120);
            bench_one(&gpu, &format!("NV {name} HEVC SDR @120"), hevc, w, h, false, 120);
            bench_one(&gpu, &format!("NV {name} H444 SDR @120"), h444, w, h, false, 120);
        }
        bench_one(&gpu, "NV 1440p AV1 SDR @240", av1, 2560, 1440, false, 240);
        bench_one(&gpu, "NV 4K AV1 SDR @240", av1, 3840, 2160, false, 240);
    }

    // Also benchmark AMD discrete GPU if present
    let amd_luid = unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
        let mut i = 0u32;
        let mut best = None;
        while let Ok(a) = factory.EnumAdapters1(i) {
            let d = a.GetDesc1().unwrap();
            if d.VendorId == 0x1002 && d.DedicatedVideoMemory > 4 * 1024 * 1024 * 1024 {
                best = Some((d.AdapterLuid.LowPart, d.AdapterLuid.HighPart));
                break;
            }
            i += 1;
        }
        best
    };
    if let Some(luid) = amd_luid {
        if let Ok(gpu) = Gpu::on_adapter(luid) {
            eprintln!("=== AMD ({}) ===", gpu.adapter);
            let hevc = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 };
            for (name, w, h) in [("1080p", 1920, 1080), ("1440p", 2560, 1440), ("4K", 3840, 2160)] {
                bench_one(&gpu, &format!("AMD {name} HEVC SDR @120"), hevc, w, h, false, 120);
            }
        }
    }
}
