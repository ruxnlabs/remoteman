//! Decoding with FFmpeg's libavcodec on the GPU (Vulkan Video, VA-API or NVDEC), falling back to
//! the CPU.
//!
//! A picture never comes to CPU memory unless there is no other way:
//! - NVDEC pictures are copied, on the GPU, into memory that leaves as a DMA-BUF
//!   (`cuda_export`).
//! - Vulkan and VA-API surfaces are handed out as DMA-BUFs as they are.
//! - The compositor takes the DMA-BUF as it is (`present`).
//! - Only when neither works (a software decoder, or the GPU path failing) is the picture copied
//!   down into planes, which is far slower and is reported as such.

use std::ffi::CStr;
use std::ptr;
use std::sync::Once;

use anyhow::{Context, Result, bail};
use ff::codec::{self, threading};
use ff::ffi;
use ff::format::Pixel;
use ff::util::frame::Video;
use ffmpeg_next as ff;
use remoteman_core::Codec;

/// How a picture's samples are laid out, in GTK's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// 8-bit 4:2:0, Y then interleaved CbCr.
    Nv12,
    /// 10-bit 4:2:0 in 16-bit words (high bits), Y then interleaved CbCr.
    P010,
    /// 4:4:4 in 16-bit words (high bits), three planes.
    Yuv444High16,
    /// 10-bit 4:4:4 in the low bits of 16-bit words, three planes.
    Yuv444Low10,
}

/// One decoded picture.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
}

pub enum Pixels {
    /// In CPU memory: the planes one after another in `data`.
    Memory {
        layout: Layout,
        data: Vec<u8>,
        /// Where each plane starts in `data`, and its bytes per row.
        planes: Vec<(usize, usize)>,
    },
    /// Still on the GPU, as a DMA-BUF.
    Dmabuf {
        /// The DRM format code of the whole picture (e.g. `P010`).
        fourcc: u32,
        modifier: u64,
        /// Each plane's descriptor, offset and bytes per row.
        planes: Vec<(i32, u32, u32)>,
        /// Keeps the surface and its descriptors alive; drop it when the picture is no longer shown.
        hold: Box<dyn Send>,
    },
}

/// A decoded surface mapped out as a DMA-BUF.
pub struct Surface(*mut ffi::AVFrame);

// SAFETY: an AVFrame holding references; freeing it from another thread is fine.
unsafe impl Send for Surface {}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: we own this frame.
        unsafe { ffi::av_frame_free(&mut self.0) };
    }
}

const fn fourcc(c: &[u8; 4]) -> u32 {
    c[0] as u32 | (c[1] as u32) << 8 | (c[2] as u32) << 16 | (c[3] as u32) << 24
}

fn init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = ff::init();
        ff::util::log::set_level(ff::util::log::Level::Fatal);
    });
}

/// GPU decoders to try, best first. `REMOTEMAN_HWDEC=cuda|vaapi|vulkan|none` picks one.
fn hw_candidates() -> Vec<ffi::AVHWDeviceType> {
    match std::env::var("REMOTEMAN_HWDEC").ok() {
        Some(one) if ["none", "cuda", "vaapi", "vulkan"].contains(&one.as_str()) => order(Some(&one), None),
        _ => order(None, crate::gpu::drawing_card().map(|c| c.vendor)),
    }
}

/// The decoders to try for a `REMOTEMAN_HWDEC` value, or else for the vendor of the card the
/// window is drawn on (`None`: not known).
fn order(asked: Option<&str>, window: Option<Option<u32>>) -> Vec<ffi::AVHWDeviceType> {
    use ffi::AVHWDeviceType::*;
    match asked {
        Some("none") => vec![],
        Some("cuda") => vec![AV_HWDEVICE_TYPE_CUDA],
        Some("vaapi") => vec![AV_HWDEVICE_TYPE_VAAPI],
        Some("vulkan") => vec![AV_HWDEVICE_TYPE_VULKAN],
        // The window is drawn on another card than NVIDIA's (a laptop with two, where the
        // integrated card was chosen): decode there too. NVDEC would wake the NVIDIA card,
        // and its pictures can't be drawn on the other card's OpenGL, so each would be copied
        // through the CPU. NVIDIA comes last, for when this card decodes nothing.
        _ if matches!(window, Some(Some(v)) if v != crate::gpu::NVIDIA) => vec![AV_HWDEVICE_TYPE_VAAPI, AV_HWDEVICE_TYPE_VULKAN, AV_HWDEVICE_TYPE_CUDA],
        // NVDEC where there is an NVIDIA GPU: its Vulkan decoder's pictures can't leave as real
        // DMA-BUFs (seen on driver 620: no modifier, no plane layout), and copying those down is
        // slower than copying NVDEC's. Elsewhere VA-API, whose surfaces go to GTK without a copy.
        _ => vec![AV_HWDEVICE_TYPE_CUDA, AV_HWDEVICE_TYPE_VAAPI, AV_HWDEVICE_TYPE_VULKAN],
    }
}

/// The render nodes to ask for VA-API, in turn: `REMOTEMAN_VAAPI_DEVICE` alone if set, else the
/// window's card first, then the others in order.
fn vaapi_nodes(asked: Option<String>, window: Option<&str>, mut all: Vec<String>) -> Vec<String> {
    if let Some(one) = asked {
        return vec![one];
    }
    all.sort();
    if let Some(w) = window && let Some(i) = all.iter().position(|n| n == w) {
        let first = all.remove(i);
        all.insert(0, first);
    }
    all
}

fn codec_has_hw(codec: &ff::Codec, kind: ffi::AVHWDeviceType) -> bool {
    for i in 0.. {
        // SAFETY: the codec is a static AVCodec; its configs end with a null.
        let config = unsafe { ffi::avcodec_get_hw_config(codec.as_ptr(), i) };
        if config.is_null() {
            return false;
        }
        // SAFETY: non-null configs are static.
        let config = unsafe { &*config };
        if config.device_type == kind && config.methods & ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0 {
            return true;
        }
    }
    false
}

struct HwDevice(*mut ffi::AVBufferRef);

// SAFETY: FFmpeg device contexts are reference counted and thread safe.
unsafe impl Send for HwDevice {}

impl Drop for HwDevice {
    fn drop(&mut self) {
        // SAFETY: we own this reference.
        unsafe { ffi::av_buffer_unref(&mut self.0) };
    }
}

fn open_hw(codec: &ff::Codec) -> Option<(HwDevice, String)> {
    for kind in hw_candidates() {
        if !codec_has_hw(codec, kind) {
            continue;
        }
        // VA-API is asked of each graphics card in turn (`REMOTEMAN_VAAPI_DEVICE` names one),
        // the window's first: FFmpeg's own choice is the first card, which on a computer with
        // two is as likely the one that can't (an NVIDIA card has no VA-API of its own) as the
        // one that can.
        let nodes: Vec<Option<std::ffi::CString>> = if kind == ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI {
            let all = std::fs::read_dir("/dev/dri").map(|d| d.flatten().map(|e| e.path().to_string_lossy().into_owned()).filter(|p| p.contains("renderD")).collect()).unwrap_or_default();
            let window = crate::gpu::drawing_card().map(|c| c.node.to_string_lossy().into_owned());
            let found = vaapi_nodes(std::env::var("REMOTEMAN_VAAPI_DEVICE").ok(), window.as_deref(), all);
            found.into_iter().filter_map(|p| std::ffi::CString::new(p).ok()).map(Some).chain([None]).collect()
        } else {
            vec![None]
        };
        for node in nodes {
            let mut dev = ptr::null_mut();
            // SAFETY: on success `dev` receives a new reference we then own; the path, if any,
            // is a valid C string for the length of the call.
            let err = unsafe { ffi::av_hwdevice_ctx_create(&mut dev, kind, node.as_ref().map_or(ptr::null(), |n| n.as_ptr()), ptr::null_mut(), 0) };
            if err >= 0 && !dev.is_null() {
                // SAFETY: a static string for every known type.
                let name = unsafe { CStr::from_ptr(ffi::av_hwdevice_get_type_name(kind)) }.to_string_lossy().into_owned();
                return Some((HwDevice(dev), name));
            }
        }
    }
    None
}

pub struct Decoder {
    /// First, so that it goes first: it uses the decoder's CUDA context, which goes with the
    /// decoder and its device.
    exporter: Option<crate::cuda_export::Exporter>,
    decoder: ff::decoder::Video,
    _hw: Option<HwDevice>,
    frame: Video,
    /// Where the decoder is asked for its next picture, before it becomes `frame`.
    next: Video,
    download: Video,
    /// Hand surfaces out as DMA-BUFs (until that fails once).
    export: bool,
    /// Hand NVDEC pictures out as DMA-BUFs (until that fails once), through this.
    gpu: bool,
    /// e.g. "av1 (vulkan)".
    pub name: String,
}

impl Decoder {
    pub fn new(codec: Codec) -> Result<Self> {
        init();
        // FFmpeg's own AV1 decoder is the one that decodes on the GPU; `find` may hand back a
        // software one first. When no hardware device is available for AV1, fall back to
        // libdav1d because FFmpeg's native `av1` decoder has no software path.
        let mut found = match codec {
            Codec::Av1 => ff::decoder::find_by_name("av1").or_else(|| ff::decoder::find(codec::Id::AV1)),
            Codec::Hevc => ff::decoder::find(codec::Id::HEVC),
        }
        .with_context(|| format!("FFmpeg has no {codec:?} decoder"))?;
        let hw = open_hw(&found);
        if hw.is_none() && codec == Codec::Av1 {
            if let Some(dav1d) = ff::decoder::find_by_name("libdav1d") {
                found = dav1d;
            }
        }
        let mut ctx = codec::Context::new_with_codec(found);
        // Slice threads add no delay; frame threads would hold every picture back.
        ctx.set_threading(threading::Config { kind: threading::Type::Slice, count: 0 });
        ctx.set_flags(codec::Flags::LOW_DELAY);
        let name = match &hw {
            Some((dev, kind)) => {
                // SAFETY: the context takes its own reference to the device.
                unsafe { (*ctx.as_mut_ptr()).hw_device_ctx = ffi::av_buffer_ref(dev.0) };
                format!("{} ({kind})", found.name())
            }
            None => format!("{} (cpu)", found.name()),
        };
        let decoder = ctx.decoder().video().context("open decoder")?;
        Ok(Self { decoder, _hw: hw.map(|(d, _)| d), frame: Video::empty(), next: Video::empty(), download: Video::empty(), exporter: None, export: std::env::var("REMOTEMAN_DMABUF").as_deref() != Ok("0"), gpu: std::env::var("REMOTEMAN_GL").as_deref() != Ok("0"), name })
    }

    /// Reset internal decoder buffers after a corrupted frame / stream glitch.
    pub fn flush(&mut self) {
        // SAFETY: `self.decoder` owns a valid open AVCodecContext.
        unsafe { ffi::avcodec_flush_buffers(self.decoder.as_mut_ptr()) };
    }

    /// Stop handing out GPU pictures (the window couldn't take one) and copy them down from now on.
    pub fn stop_exporting(&mut self) {
        self.export = false;
        self.gpu = false;
    }

    /// The NVDEC picture in `self.frame`, copied on the GPU into a DMA-BUF.
    fn cuda_export(&mut self) -> Result<Option<Pixels>> {
        // SAFETY: the frame's own pointer, valid while `self.frame` is.
        let src = unsafe { self.frame.as_ptr() };
        // SAFETY: `self.frame` is a CUDA frame, so its frames and device contexts exist; a CUDA
        // device context starts with its CUcontext.
        let context = unsafe {
            anyhow::ensure!(!(*src).hw_frames_ctx.is_null(), "the picture has no frames context");
            let frames = (*(*src).hw_frames_ctx).data as *const ffi::AVHWFramesContext;
            *((*(*frames).device_ctx).hwctx as *const usize)
        };
        if self.exporter.is_none() {
            self.exporter = Some(crate::cuda_export::Exporter::new(context)?);
        }
        // SAFETY: a decoded CUDA frame of this decoder, whose context the exporter was made for.
        unsafe { self.exporter.as_mut().unwrap().export(src) }
    }

    /// The surface in `self.frame` as a DMA-BUF, if this GPU and format allow it.
    fn export_surface(&self) -> Option<Pixels> {
        // SAFETY: `self.frame` is a valid hardware frame; the mapped frame is ours until it is
        // wrapped in `Surface`, which frees it. The descriptor lives as long as the mapped frame.
        unsafe {
            let src = self.frame.as_ptr();
            if (*src).hw_frames_ctx.is_null() {
                return None;
            }
            let sw = (*((*(*src).hw_frames_ctx).data as *const ffi::AVHWFramesContext)).sw_format;
            let mut mapped = ffi::av_frame_alloc();
            (*mapped).format = ffi::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
            if ffi::av_hwframe_map(mapped, src, ffi::AV_HWFRAME_MAP_READ as i32) < 0 {
                ffi::av_frame_free(&mut mapped);
                return None;
            }
            let hold = Surface(mapped);
            let d = &*((*mapped).data[0] as *const ffi::AVDRMFrameDescriptor);
            let mut planes = Vec::new();
            for layer in &d.layers[..d.nb_layers as usize] {
                for plane in &layer.planes[..layer.nb_planes as usize] {
                    planes.push((d.objects[plane.object_index as usize].fd, plane.offset as u32, plane.pitch as u32));
                }
            }
            // One layer describes the whole picture; several describe a plane each, and then the
            // picture's own code comes from the pixel format.
            let code = if d.nb_layers == 1 {
                d.layers[0].format
            } else {
                match sw {
                    ffi::AVPixelFormat::AV_PIX_FMT_NV12 => fourcc(b"NV12"),
                    ffi::AVPixelFormat::AV_PIX_FMT_P010LE => fourcc(b"P010"),
                    _ => return None,
                }
            };
            if std::env::var_os("REMOTEMAN_DEBUG").is_some() {
                let c = code.to_le_bytes();
                eprintln!(
                    "dmabuf: {} layers, {} objects, code {} modifier {:#x}, planes {:?}",
                    d.nb_layers,
                    d.nb_objects,
                    String::from_utf8_lossy(&c),
                    d.objects[0].format_modifier,
                    planes
                );
            }
            // A buffer with no layout to speak of can't be handed to anyone else.
            const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
            if planes.is_empty() || planes.len() > 4 || d.objects[0].format_modifier == MOD_INVALID {
                return None;
            }
            Some(Pixels::Dmabuf { fourcc: code, modifier: d.objects[0].format_modifier, planes, hold: Box::new(hold) })
        }
    }

    /// Feed one frame as the core delivers it; returns its picture.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Picture>> {
        let packet = ff::Packet::copy(data);
        // A decoder that is full takes nothing more until pictures have been taken from it:
        // take one and offer the packet again. (It used to be dropped at that point, which
        // left every later frame leaning on one the decoder never saw.)
        let mut got = false;
        let again = |e: &ff::Error| matches!(e, ff::Error::Other { errno } if *errno == ff::util::error::EAGAIN);
        for _ in 0..8 {
            match self.decoder.send_packet(&packet) {
                Ok(()) => break,
                Err(e) if again(&e) => match self.decoder.receive_frame(&mut self.next) {
                    Ok(()) => {
                        std::mem::swap(&mut self.frame, &mut self.next);
                        got = true;
                    }
                    Err(e) if again(&e) => break,
                    Err(e) => return Err(e).context("decode"),
                },
                Err(e) => return Err(e).context("decode"),
            }
        }
        // Every picture that is ready, the newest kept: one behind is one frame late for good.
        // (Into a frame of its own: asking when there is none empties the frame asked into.)
        loop {
            match self.decoder.receive_frame(&mut self.next) {
                Ok(()) => {
                    std::mem::swap(&mut self.frame, &mut self.next);
                    got = true;
                }
                Err(e) if again(&e) => break,
                Err(e) => return Err(e).context("decode"),
            }
        }
        if !got {
            return Ok(None);
        }
        let mut frame = &self.frame;
        if self.export && matches!(frame.format(), Pixel::VAAPI | Pixel::VULKAN) {
            match self.export_surface() {
                Some(pixels) => return Ok(Some(Picture { width: frame.width(), height: frame.height(), pixels })),
                None => self.export = false,
            }
        }
        if self.gpu && frame.format() == Pixel::CUDA {
            let (width, height) = (frame.width(), frame.height());
            match self.cuda_export() {
                Ok(Some(pixels)) => return Ok(Some(Picture { width, height, pixels })),
                // 4:4:4: in memory.
                Ok(None) => {}
                Err(e) => {
                    eprintln!("remoteman: NVDEC's pictures can't leave as DMA-BUFs, so they are copied down: {e:#}");
                    self.gpu = false;
                    self.exporter = None;
                }
            }
            frame = &self.frame;
        }
        if matches!(frame.format(), Pixel::CUDA | Pixel::VAAPI | Pixel::VULKAN) {
            // SAFETY: both frames are valid; the copy lands in a fresh CPU frame.
            unsafe {
                ffi::av_frame_unref(self.download.as_mut_ptr());
                let err = ffi::av_hwframe_transfer_data(self.download.as_mut_ptr(), frame.as_ptr(), 0);
                anyhow::ensure!(err >= 0, "copy the picture from the GPU: {}", ff::Error::from(err));
            }
            frame = &self.download;
        }
        let (w, h) = (frame.width() as usize, frame.height() as usize);
        match frame.format() {
            Pixel::YUV420P => {
                let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                let y_stride = frame.stride(0);
                let uv_stride = cw * 2;
                let mut data = Vec::with_capacity(y_stride * h + uv_stride * ch);
                let mut planes = Vec::with_capacity(2);
                planes.push((0, y_stride));
                data.extend_from_slice(&frame.data(0)[..y_stride * h]);
                planes.push((data.len(), uv_stride));
                let (u_data, u_stride) = (frame.data(1), frame.stride(1));
                let (v_data, v_stride) = (frame.data(2), frame.stride(2));
                for row in 0..ch {
                    let u_row = &u_data[row * u_stride..];
                    let v_row = &v_data[row * v_stride..];
                    for x in 0..cw {
                        data.push(u_row[x]);
                        data.push(v_row[x]);
                    }
                }
                return Ok(Some(Picture { width: frame.width(), height: frame.height(), pixels: Pixels::Memory { layout: Layout::Nv12, data, planes } }));
            }
            Pixel::YUV420P10LE => {
                let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                let y_out_stride = w * 2;
                let uv_out_stride = cw * 4;
                let mut data = Vec::with_capacity(y_out_stride * h + uv_out_stride * ch);
                let mut planes = Vec::with_capacity(2);
                planes.push((0, y_out_stride));
                let (y_data, y_stride) = (frame.data(0), frame.stride(0));
                for row in 0..h {
                    let y_row = &y_data[row * y_stride..];
                    for x in 0..w {
                        let s = u16::from_le_bytes([y_row[x * 2], y_row[x * 2 + 1]]) << 6;
                        data.extend_from_slice(&s.to_le_bytes());
                    }
                }
                planes.push((data.len(), uv_out_stride));
                let (u_data, u_stride) = (frame.data(1), frame.stride(1));
                let (v_data, v_stride) = (frame.data(2), frame.stride(2));
                for row in 0..ch {
                    let u_row = &u_data[row * u_stride..];
                    let v_row = &v_data[row * v_stride..];
                    for x in 0..cw {
                        let u = u16::from_le_bytes([u_row[x * 2], u_row[x * 2 + 1]]) << 6;
                        let v = u16::from_le_bytes([v_row[x * 2], v_row[x * 2 + 1]]) << 6;
                        data.extend_from_slice(&u.to_le_bytes());
                        data.extend_from_slice(&v.to_le_bytes());
                    }
                }
                return Ok(Some(Picture { width: frame.width(), height: frame.height(), pixels: Pixels::Memory { layout: Layout::P010, data, planes } }));
            }
            Pixel::YUV444P => {
                let out_stride = w * 2;
                let mut data = Vec::with_capacity(out_stride * h * 3);
                let mut planes = Vec::with_capacity(3);
                for p in 0..3 {
                    planes.push((data.len(), out_stride));
                    let (src, stride) = (frame.data(p), frame.stride(p));
                    for row in 0..h {
                        let r = &src[row * stride..];
                        for x in 0..w {
                            let s = (r[x] as u16) << 8;
                            data.extend_from_slice(&s.to_le_bytes());
                        }
                    }
                }
                return Ok(Some(Picture { width: frame.width(), height: frame.height(), pixels: Pixels::Memory { layout: Layout::Yuv444High16, data, planes } }));
            }
            _ => {}
        }
        let (layout, plane_count, chroma_rows) = match frame.format() {
            Pixel::NV12 => (Layout::Nv12, 2, frame.height().div_ceil(2)),
            Pixel::P010LE => (Layout::P010, 2, frame.height().div_ceil(2)),
            Pixel::YUV444P16LE | Pixel::YUV444P10MSBLE | Pixel::YUV444P10MSB => (Layout::Yuv444High16, 3, frame.height()),
            Pixel::YUV444P10LE => (Layout::Yuv444Low10, 3, frame.height()),
            other => bail!("the decoder gave {other:?} pictures, which the viewer can't show yet"),
        };
        let mut data = Vec::new();
        let mut planes = Vec::with_capacity(plane_count);
        for p in 0..plane_count {
            let rows = if p == 0 { frame.height() } else { chroma_rows } as usize;
            let stride = frame.stride(p);
            planes.push((data.len(), stride));
            data.extend_from_slice(&frame.data(p)[..stride * rows]);
        }
        Ok(Some(Picture { width: frame.width(), height: frame.height(), pixels: Pixels::Memory { layout, data, planes } }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffi::AVHWDeviceType::*;

    #[test]
    fn nvidia_window_or_unknown_keeps_nvdec_first() {
        let today = vec![AV_HWDEVICE_TYPE_CUDA, AV_HWDEVICE_TYPE_VAAPI, AV_HWDEVICE_TYPE_VULKAN];
        assert_eq!(order(None, Some(Some(0x10de))), today);
        assert_eq!(order(None, None), today);
        assert_eq!(order(None, Some(None)), today);
    }

    #[test]
    fn other_window_card_puts_nvdec_last() {
        for vendor in [0x1002, 0x8086] {
            assert_eq!(order(None, Some(Some(vendor))), vec![AV_HWDEVICE_TYPE_VAAPI, AV_HWDEVICE_TYPE_VULKAN, AV_HWDEVICE_TYPE_CUDA]);
        }
    }

    #[test]
    fn asked_wins() {
        assert_eq!(order(Some("cuda"), Some(Some(0x1002))), vec![AV_HWDEVICE_TYPE_CUDA]);
        assert_eq!(order(Some("none"), Some(Some(0x10de))), vec![]);
    }

    #[test]
    fn window_node_first() {
        let all = || vec!["/dev/dri/renderD129".to_string(), "/dev/dri/renderD128".to_string()];
        assert_eq!(vaapi_nodes(None, Some("/dev/dri/renderD129"), all()), ["/dev/dri/renderD129", "/dev/dri/renderD128"]);
        assert_eq!(vaapi_nodes(None, None, all()), ["/dev/dri/renderD128", "/dev/dri/renderD129"]);
        assert_eq!(vaapi_nodes(Some("/dev/dri/renderD130".into()), Some("/dev/dri/renderD129"), all()), ["/dev/dri/renderD130"]);
    }
}
