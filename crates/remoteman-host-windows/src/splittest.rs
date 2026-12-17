//! What NVENC's split encoding costs the picture (`encode::SPLIT`): the same moving
//! pictures encoded at the same bitrates with each split. This writes the streams and the pictures
//! that went into the encoder (after the conversion, as planar 4:2:0 10-bit) to
//! `REMOTEMAN_TEST_OUT`, with a line for each stream in `streams.tsv`; `tools/split-quality.py`
//! decodes and compares them. No capture, no
//! display driver. Needs an NVIDIA GPU with NVENC.
//!
//! - `REMOTEMAN_QUALITY_CASES=WxH:av1|hevc:MBIT:FPS,...` (default: 4K and 1440p, both codecs).
//! - `REMOTEMAN_QUALITY_SPLITS=0,3` (0 the driver's choice, 1 none, 2 to 4 strips).
//! - `REMOTEMAN_QUALITY_PICTURE=FILE` with `REMOTEMAN_QUALITY_PICTURE_SIZE=WxH`: a desktop's
//!   picture as raw BGRA, for the "desktop" pictures (tiled to the size, most of it scrolling as
//!   a page does). Without it only the "game" pictures are made.
//!
//! The "game" pictures are drawn here: a textured ground in perspective that the camera moves
//! over, hills and a sky that pan, the whole view bobbing, things crossing it, and a still
//! overlay with hard edges. Little detail at the top and much at the bottom, which is what strips
//! with a rate control each have to cope with.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Instant;

use remoteman_core::{Chroma, Codec, Mode};
use remoteman_encode::How;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11ShaderResourceView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};

use crate::capture::Gpu;
use crate::convert::{Converter, Input, Output};
use crate::encode::{self, Settings};

/// How many of the first pictures are left out of the comparison: the stream's first keyframe
/// and the frames that settle after it.
const SKIP: u32 = 30;

/// `REMOTEMAN_QUALITY_FRAMES` (default 90).
fn frames() -> u32 {
    std::env::var("REMOTEMAN_QUALITY_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(90).max(SKIP + 10)
}

fn hash(x: u32, y: u32, k: u32) -> f32 {
    let mut v = x.wrapping_mul(0x85eb_ca6b) ^ y.wrapping_mul(0xc2b2_ae35) ^ k.wrapping_mul(0x27d4_eb2f);
    v ^= v >> 15;
    v = v.wrapping_mul(0x2c1b_3c6d);
    v ^= v >> 12;
    v = v.wrapping_mul(0x297a_2d39);
    v ^= v >> 15;
    (v & 0xffff) as f32 / 65535.0
}

/// Value noise that repeats every `period` cells, 0 to 1.
fn noise(x: f32, y: f32, period: u32, k: u32) -> f32 {
    let (xi, yi) = (x.floor(), y.floor());
    let (fx, fy) = (x - xi, y - yi);
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let at = |dx: i64, dy: i64| hash((xi as i64 + dx).rem_euclid(period as i64) as u32, (yi as i64 + dy).rem_euclid(period as i64) as u32, k);
    let top = at(0, 0) + (at(1, 0) - at(0, 0)) * sx;
    let bottom = at(0, 1) + (at(1, 1) - at(0, 1)) * sx;
    top + (bottom - top) * sy
}

/// Several octaves of it over a square that repeats, 0 to 1.
fn fbm(u: f32, v: f32, cells: u32, octaves: u32, k: u32) -> f32 {
    let (mut sum, mut weight, mut total) = (0.0, 1.0, 0.0);
    for o in 0..octaves {
        let c = cells << o;
        sum += weight * noise(u * c as f32, v * c as f32, c, k + o);
        total += weight;
        weight *= 0.55;
    }
    sum / total
}

/// A square texture that repeats, with its smaller copies (each half the last), RGB as floats.
struct Texture {
    levels: Vec<(usize, Vec<[f32; 3]>)>,
}

impl Texture {
    fn ground() -> Self {
        const N: usize = 1024;
        let mut top = vec![[0.0f32; 3]; N * N];
        for y in 0..N {
            for x in 0..N {
                let (u, v) = (x as f32 / N as f32, y as f32 / N as f32);
                let broad = fbm(u, v, 4, 4, 1);
                let fine = fbm(u, v, 64, 4, 9);
                let grass = [0.16 + 0.20 * fine, 0.34 + 0.30 * fine, 0.10 + 0.12 * fine];
                let dirt = [0.42 + 0.25 * fine, 0.33 + 0.22 * fine, 0.22 + 0.16 * fine];
                let t = ((broad - 0.45) * 6.0).clamp(0.0, 1.0);
                let mut c = [grass[0] + (dirt[0] - grass[0]) * t, grass[1] + (dirt[1] - grass[1]) * t, grass[2] + (dirt[2] - grass[2]) * t];
                // A road down the middle with a broken line, and slabs: hard edges.
                let across = (u - 0.5).abs();
                if across < 0.09 {
                    let g = 0.22 + 0.10 * fine;
                    c = [g, g, g + 0.01];
                    if across < 0.006 && (v * 8.0).fract() < 0.5 {
                        c = [0.92, 0.88, 0.60];
                    }
                    if (across - 0.085).abs() < 0.003 {
                        c = [0.85, 0.85, 0.85];
                    }
                } else if (x % 128 < 2 || y % 128 < 2) && broad > 0.55 {
                    c = [c[0] * 0.55, c[1] * 0.55, c[2] * 0.55];
                }
                top[y * N + x] = c;
            }
        }
        let mut levels = vec![(N, top)];
        while levels.last().unwrap().0 > 8 {
            let (n, last) = levels.last().unwrap();
            let half = n / 2;
            let mut next = vec![[0.0f32; 3]; half * half];
            for y in 0..half {
                for x in 0..half {
                    for c in 0..3 {
                        next[y * half + x][c] = (last[2 * y * n + 2 * x][c] + last[2 * y * n + 2 * x + 1][c] + last[(2 * y + 1) * n + 2 * x][c] + last[(2 * y + 1) * n + 2 * x + 1][c]) / 4.0;
                    }
                }
            }
            levels.push((half, next));
        }
        Texture { levels }
    }

    fn at(&self, level: usize, u: f32, v: f32) -> [f32; 3] {
        let (n, px) = &self.levels[level.min(self.levels.len() - 1)];
        let (x, y) = (u.rem_euclid(1.0) * *n as f32 - 0.5, v.rem_euclid(1.0) * *n as f32 - 0.5);
        let (xi, yi) = (x.floor(), y.floor());
        let (fx, fy) = (x - xi, y - yi);
        let get = |dx: i64, dy: i64| px[(yi as i64 + dy).rem_euclid(*n as i64) as usize * n + (xi as i64 + dx).rem_euclid(*n as i64) as usize];
        let (a, b, c, d) = (get(0, 0), get(1, 0), get(0, 1), get(1, 1));
        std::array::from_fn(|i| (a[i] + (b[i] - a[i]) * fx) * (1.0 - fy) + (c[i] + (d[i] - c[i]) * fx) * fy)
    }

    /// Sampled where one screen pixel covers `footprint` of the texture's own pixels.
    fn sample(&self, u: f32, v: f32, footprint: f32) -> [f32; 3] {
        let level = footprint.max(1.0).log2();
        let (lo, t) = (level.floor() as usize, level.fract());
        let (a, b) = (self.at(lo, u, v), self.at(lo + 1, u, v));
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
    }
}

/// One "game" picture as BGRA.
fn game(ground: &Texture, w: usize, h: usize, f: u32, out: &mut [u8]) {
    let (wf, hf, t) = (w as f32, h as f32, f as f32);
    let scale = hf / 2160.0;
    // The view bobs (everything moves up and down a few pixels a frame) and pans.
    let horizon = hf * 0.42 + hf * 0.02 * (t * 0.07).sin();
    let pan = t * 7.0 * scale;
    let (forward, strafe) = (t * 0.035, (t * 0.05).sin() * 0.15);
    let fog = [0.66f32, 0.74, 0.86];
    let hills_at: Vec<f32> = (0..w).map(|x| hf * (0.03 + 0.12 * fbm((x as f32 + pan) / (wf * 1.5), 0.0, 6, 5, 40))).collect();
    for y in 0..h {
        let yf = y as f32;
        let row = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let xf = x as f32;
            let hills = hills_at[x];
            let mut c = if yf < horizon - hills {
                // Sky, and clouds drifting.
                let up = 1.0 - yf / horizon.max(1.0);
                let cloud = ((fbm((xf + pan * 0.5 + t * scale) / (hf * 1.2), yf / (hf * 0.5), 3, 5, 70) - 0.5) * 4.0).clamp(0.0, 1.0) * 0.85;
                let sky = [0.62 - 0.40 * up, 0.74 - 0.34 * up, 0.92 - 0.14 * up];
                [sky[0] + (1.0 - sky[0]) * cloud, sky[1] + (1.0 - sky[1]) * cloud, sky[2] + (1.0 - sky[2]) * cloud]
            } else if yf < horizon {
                // Hills: rock with some grain, lighter towards the fog at their foot.
                let grain = fbm((xf + pan) / (hf * 0.25), yf / (hf * 0.25), 8, 4, 55);
                let foot = ((yf - (horizon - hills)) / hills.max(1.0)).clamp(0.0, 1.0);
                let rock = [0.24 + 0.22 * grain, 0.27 + 0.20 * grain, 0.30 + 0.18 * grain];
                std::array::from_fn(|i| rock[i] + (fog[i] - rock[i]) * foot * 0.6)
            } else {
                // The ground in perspective: far at the horizon, near at the bottom.
                let depth = hf * 0.5 / (yf - horizon + 1.0);
                let u = (xf - wf / 2.0) / hf * depth * 0.9 + 0.5 + strafe;
                let v = depth * 0.5 + forward;
                let tex = ground.sample(u, v, depth * 1024.0 * 0.9 / hf);
                let far = (depth / 24.0).clamp(0.0, 1.0).powf(0.7);
                std::array::from_fn(|i| tex[i] + (fog[i] - tex[i]) * far)
            };
            // Things crossing the view, each at its own speed.
            for k in 0..3u32 {
                let (size, speed) = (hf * (0.05 + 0.03 * k as f32), (5.0 + 4.0 * k as f32) * scale * if k % 2 == 0 { 1.0 } else { -1.0 });
                let cx = (wf * (0.2 + 0.3 * k as f32) + t * speed).rem_euclid(wf);
                let cy = hf * (0.5 + 0.13 * k as f32) + hf * 0.03 * (t * 0.11 + k as f32).sin();
                let (dx, dy) = (xf - cx, yf - cy);
                if dx.abs() < size && dy.abs() < size * 0.6 {
                    let stripe = if ((dx + size) / (size * 0.25)) as u32 % 2 == 0 { 0.9 } else { 0.55 };
                    c = [stripe * (0.9 - 0.3 * k as f32), stripe * (0.25 + 0.3 * k as f32), stripe * 0.2];
                }
            }
            // The still overlay: a map, a bar, a crosshair, rows of small blocks like text.
            let (mx, my, ms) = (wf - hf * 0.22, hf * 0.04, hf * 0.18);
            if xf >= mx && xf < mx + ms && yf >= my && yf < my + ms {
                let edge = xf < mx + 3.0 || xf >= mx + ms - 3.0 || yf < my + 3.0 || yf >= my + ms - 3.0;
                c = if edge { [0.95, 0.95, 0.95] } else { ground.at(1, (xf - mx) / ms * 0.5, (yf - my) / ms * 0.5) };
            }
            if xf >= hf * 0.04 && xf < hf * 0.34 && yf >= hf * 0.92 && yf < hf * 0.945 {
                c = if xf < hf * 0.25 { [0.85, 0.15, 0.12] } else { [0.12, 0.12, 0.12] };
            }
            if ((xf - wf / 2.0).abs() < 1.5 * scale.max(1.0) && (yf - hf / 2.0).abs() < hf * 0.012) || ((yf - hf / 2.0).abs() < 1.5 * scale.max(1.0) && (xf - wf / 2.0).abs() < hf * 0.012) {
                c = [1.0, 1.0, 1.0];
            }
            let cell = (6.0 * scale).max(3.0);
            if xf >= hf * 0.04 && xf < hf * 0.30 && yf >= hf * 0.04 && yf < hf * 0.13 {
                let (cxi, cyi) = (((xf - hf * 0.04) / cell) as u32, ((yf - hf * 0.04) / cell) as u32);
                if cyi % 4 != 3 && hash(cxi, cyi, 300) > 0.45 {
                    c = [0.96, 0.96, 0.90];
                }
            }
            row[x * 4] = (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            row[x * 4 + 1] = (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            row[x * 4 + 2] = (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            row[x * 4 + 3] = 255;
        }
    }
}

/// One "desktop" picture as BGRA: `picture` tiled, a still strip at the top (a title and tool
/// bar) and the rest scrolling up eight pixels a frame.
fn desktop(picture: &[u8], (pw, ph): (usize, usize), w: usize, h: usize, f: u32, out: &mut [u8]) {
    let still = h / 18;
    for y in 0..h {
        let from = if y < still { y % ph } else { (y + f as usize * 8) % ph };
        for x0 in (0..w).step_by(pw) {
            let n = pw.min(w - x0);
            out[(y * w + x0) * 4..(y * w + x0 + n) * 4].copy_from_slice(&picture[from * pw * 4..(from * pw + n) * 4]);
        }
    }
}

fn texture(gpu: &Gpu, w: u32, h: u32, bgra: &[u8]) -> ID3D11ShaderResourceView {
    let desc = D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: bgra.as_ptr() as *const _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
    // SAFETY: the pixels live through the call, which copies them.
    unsafe {
        let mut tex = None;
        gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex)).unwrap();
        let mut view = None;
        gpu.device.CreateShaderResourceView(&tex.unwrap(), None, Some(&mut view)).unwrap();
        view.unwrap()
    }
}

/// The converter's P010 picture, written as planar 4:2:0 with 10 bits in 16 (yuv420p10le).
fn write_planar(gpu: &Gpu, staging: &ID3D11Texture2D, converted: &ID3D11Texture2D, w: usize, h: usize, out: &mut dyn Write) {
    let mut planes = vec![0u16; w * h * 3 / 2];
    // SAFETY: a staging texture mapped for reading, rows read within its pitch.
    unsafe {
        gpu.context.CopyResource(staging, converted);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        gpu.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
        let base = m.pData as *const u8;
        let (luma, chroma) = planes.split_at_mut(w * h);
        let (cb, cr) = chroma.split_at_mut(w * h / 4);
        for y in 0..h {
            let row = std::slice::from_raw_parts(base.add(y * m.RowPitch as usize) as *const u16, w);
            for x in 0..w {
                luma[y * w + x] = row[x] >> 6;
            }
        }
        for y in 0..h / 2 {
            let row = std::slice::from_raw_parts(base.add((h + y) * m.RowPitch as usize) as *const u16, w);
            for x in 0..w / 2 {
                cb[y * (w / 2) + x] = row[2 * x] >> 6;
                cr[y * (w / 2) + x] = row[2 * x + 1] >> 6;
            }
        }
        gpu.context.Unmap(staging, 0);
    }
    // SAFETY: u16s read as their bytes, on a little-endian machine.
    out.write_all(unsafe { std::slice::from_raw_parts(planes.as_ptr() as *const u8, planes.len() * 2) }).unwrap();
}

#[test]
#[ignore]
fn split_quality() {
    let dir = PathBuf::from(std::env::var_os("REMOTEMAN_TEST_OUT").expect("REMOTEMAN_TEST_OUT: where the streams and pictures go"));
    std::fs::create_dir_all(&dir).unwrap();
    let Some(gpu) = crate::enctest::nvidia() else { return eprintln!("no NVIDIA GPU with NVENC: skipped") };
    let cases = std::env::var("REMOTEMAN_QUALITY_CASES").unwrap_or_else(|_| "3840x2160:av1:150:120,3840x2160:hevc:150:120,3840x2160:av1:60:120,3840x2160:hevc:60:120,2560x1440:av1:50:120,2560x1440:hevc:50:120,2560x1440:av1:20:120,2560x1440:hevc:20:120".into());
    let splits: Vec<u32> = std::env::var("REMOTEMAN_QUALITY_SPLITS").unwrap_or_else(|_| "0,2,3".into()).split(',').map(|v| v.parse().expect("a split")).collect();
    let picture = std::env::var_os("REMOTEMAN_QUALITY_PICTURE").map(|path| {
        let size = std::env::var("REMOTEMAN_QUALITY_PICTURE_SIZE").expect("REMOTEMAN_QUALITY_PICTURE_SIZE=WxH");
        let (pw, ph) = size.split_once('x').expect("WxH");
        let (pw, ph): (usize, usize) = (pw.parse().unwrap(), ph.parse().unwrap());
        let bytes = std::fs::read(&path).expect("the picture");
        assert_eq!(bytes.len(), pw * ph * 4, "the picture isn't {pw}x{ph} BGRA");
        (bytes, (pw, ph))
    });
    let cases: Vec<(u32, u32, &str, u32, u32)> = cases
        .split(',')
        .map(|case| {
            let part: Vec<&str> = case.split(':').collect();
            let (w, h) = part[0].split_once('x').expect("WxH");
            (w.parse().unwrap(), h.parse().unwrap(), part[1], part[2].parse().expect("Mbit/s"), part[3].parse().expect("fps"))
        })
        .collect();
    let mut sizes: Vec<(u32, u32)> = cases.iter().map(|c| (c.0, c.1)).collect();
    sizes.dedup();
    #[allow(non_snake_case)]
    let FRAMES = frames();
    // `REMOTEMAN_QUALITY_RECOVER=1`: each stream as after a loss instead. Picture 15 is kept as a
    // long-term frame, pictures 20 to 29 are left out of the written stream as if lost, and
    // picture 30 is built from the long-term frame alone; a decoder must make 30 and all after it
    // as well as ever. (`-recover` in the stream's name.)
    let recover = std::env::var("REMOTEMAN_QUALITY_RECOVER").is_ok_and(|v| v == "1");
    let ground = Texture::ground();
    let mut list = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("streams.tsv")).unwrap();
    let contents: &[&str] = if picture.is_some() { &["game", "desktop"] } else { &["game"] };
    for &(w, h) in &sizes {
        for &content in contents {
            // The pictures, drawn on all the threads there are.
            let (wu, hu) = (w as usize, h as usize);
            let began = Instant::now();
            let mut frames: Vec<Vec<u8>> = (0..FRAMES).map(|_| vec![0u8; wu * hu * 4]).collect();
            let threads = std::thread::available_parallelism().map_or(8, |n| n.get()).min(16);
            std::thread::scope(|s| {
                let mut rest: &mut [Vec<u8>] = &mut frames;
                let mut first = 0u32;
                let each = (FRAMES as usize).div_ceil(threads);
                while !rest.is_empty() {
                    let (now, later) = rest.split_at_mut(each.min(rest.len()));
                    rest = later;
                    let (ground, picture, from) = (&ground, &picture, first);
                    first += now.len() as u32;
                    s.spawn(move || {
                        for (i, out) in now.iter_mut().enumerate() {
                            match (content, picture) {
                                ("desktop", Some((px, size))) => desktop(px, *size, wu, hu, from + i as u32, out),
                                _ => game(ground, wu, hu, from + i as u32, out),
                            }
                        }
                    });
                }
            });
            let views: Vec<ID3D11ShaderResourceView> = frames.iter().map(|px| texture(&gpu, w, h, px)).collect();
            drop(frames);
            eprintln!("{content} {w}x{h}: {FRAMES} pictures drawn in {:.1} s", began.elapsed().as_secs_f32());

            let converter = Converter::new(&gpu, w, h, Input::Encoded, Output::Sdr, false).unwrap();
            // What went into the encoder, from picture SKIP on.
            let staging = {
                let desc = D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_P010, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_STAGING, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..Default::default() };
                let mut t = None;
                // SAFETY: a texture description as documented.
                unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut t)).unwrap() };
                t.unwrap()
            };
            let mut reference = std::io::BufWriter::with_capacity(1 << 24, std::fs::File::create(dir.join(format!("{content}-{w}x{h}.yuv"))).unwrap());
            for view in &views[SKIP as usize..] {
                converter.convert(&gpu, view);
                write_planar(&gpu, &staging, &converter.output, wu, hu, &mut reference);
            }
            reference.flush().unwrap();

            for &(_, _, codec, mbit, fps) in cases.iter().filter(|c| (c.0, c.1) == (w, h)) {
                let mode = Mode { codec: if codec == "av1" { Codec::Av1 } else { Codec::Hevc }, chroma: Chroma::C420, depth: 10 };
                for &split in &splits {
                    crate::encode::SPLIT.store(split, Ordering::Relaxed);
                    let mut encoder = encode::open(&gpu, &converter.output, &Settings { mode, width: w, height: h, fps, bitrate: mbit * 1_000_000, hdr: false, light: None }).unwrap();
                    let (mut stream, mut bytes, mut qp, mut ms) = (Vec::new(), 0usize, 0usize, Vec::new());
                    for (n, view) in views.iter().enumerate() {
                        converter.convert(&gpu, view);
                        // SAFETY: a live context.
                        unsafe { gpu.context.Flush() };
                        let at = Instant::now();
                        let how = How { idr: n == 0, first: n == 0, mark: (recover && n == 15).then_some(0), refer: if recover && n == 30 { 1 } else { 0 }, ..How::default() };
                        let made = encoder.encode_how(0, n as u64, how).unwrap();
                        if recover && n == 30 {
                            assert!(!made.key, "a keyframe where a frame built from the long-term one was asked for");
                            eprintln!("  picture 30: {} bytes, built from long-term frames {:#b}", made.data.len(), made.referred);
                        }
                        if !(recover && (20..30).contains(&n)) {
                            stream.extend_from_slice(made.data);
                        }
                        if n as u32 >= SKIP {
                            ms.push(at.elapsed().as_secs_f64() * 1000.0);
                            bytes += made.data.len();
                            qp += made.qp as usize;
                        }
                    }
                    ms.sort_by(f64::total_cmp);
                    let counted = (FRAMES - SKIP) as usize;
                    let name = format!("{content}-{w}x{h}-{codec}-{mbit}m-{fps}-s{split}{}.{}", if recover { "-recover" } else { "" }, if codec == "av1" { "obu" } else { "h265" });
                    std::fs::write(dir.join(&name), &stream).unwrap();
                    let (rate, qp, took) = ((bytes * 8 * fps as usize / counted) as f64 / 1e6, qp as f64 / counted as f64, ms[ms.len() / 2]);
                    eprintln!("STREAM {name}: {} KB a frame ({rate:.1} Mbit/s), quantiser {qp:.1}, encode {took:.2} ms", bytes / counted / 1000);
                    // For the comparison: the rate of the pictures it looks at.
                    writeln!(list, "{name}\t{content}\t{w}\t{h}\t{codec}\t{mbit}\t{fps}\t{split}\t{rate:.3}\t{qp:.2}\t{took:.3}\t{}", if recover { SKIP - 10 } else { SKIP }).unwrap();
                }
            }
            crate::encode::SPLIT.store(u32::MAX, Ordering::Relaxed);
        }
    }
}
