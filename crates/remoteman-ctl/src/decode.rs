//! Minimal FFmpeg software decoder and RGB24 -> JPEG/PNG encoder with a single-slot frame cache.

use std::sync::Once;

use anyhow::{Context, Result, bail};
use ff::codec::{self, threading};
use ff::ffi;
use ff::format::Pixel;
use ff::software::scaling;
use ff::util::frame::Video;
use ffmpeg_next as ff;
use remoteman_core::Codec;

use crate::protocol::ImageFormat;

fn init_ffmpeg() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = ff::init();
        ff::util::log::set_level(ff::util::log::Level::Fatal);
    });
}

/// Reference-counted handle to a single decoded `AVFrame`.
pub struct OwnedAvFrame(*mut ffi::AVFrame);

// SAFETY: `AVFrame` buffers are reference-counted and thread-safe when immutable after decode.
unsafe impl Send for OwnedAvFrame {}
unsafe impl Sync for OwnedAvFrame {}

impl OwnedAvFrame {
    fn clone_from_video(src: &Video) -> Result<Self> {
        // SAFETY: `src.as_ptr()` is a valid decoded `AVFrame`; `av_frame_clone` adds a refcount.
        let cloned = unsafe { ffi::av_frame_clone(src.as_ptr()) };
        anyhow::ensure!(!cloned.is_null(), "av_frame_clone failed");
        Ok(Self(cloned))
    }

    fn as_ptr(&self) -> *const ffi::AVFrame {
        self.0
    }

    pub fn width(&self) -> u32 {
        // SAFETY: `self.0` is non-null until `Drop`.
        unsafe { (*self.0).width as u32 }
    }

    pub fn height(&self) -> u32 {
        // SAFETY: `self.0` is non-null until `Drop`.
        unsafe { (*self.0).height as u32 }
    }

    fn format(&self) -> Pixel {
        // SAFETY: `self.0` is non-null until `Drop`, and `format` is an `AVPixelFormat`.
        let raw = unsafe { (*self.0).format };
        let pix: ffi::AVPixelFormat = unsafe { std::mem::transmute(raw) };
        Pixel::from(pix)
    }
}

impl Drop for OwnedAvFrame {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned by this struct.
        unsafe { ffi::av_frame_free(&mut self.0) };
    }
}

/// Single-slot bounded frame store: retains only the newest decoded frame.
#[derive(Default)]
pub struct LatestFrameSlot {
    slot: Option<DecodedSnapshot>,
}

pub struct DecodedSnapshot {
    pub frame: OwnedAvFrame,
    pub frame_number: u32,
    pub capture_us: u64,
}

impl LatestFrameSlot {
    pub fn store(&mut self, snapshot: DecodedSnapshot) {
        self.slot = Some(snapshot);
    }

    pub fn latest(&self) -> Option<&DecodedSnapshot> {
        self.slot.as_ref()
    }

    #[cfg(test)]
    pub fn frame_count(&self) -> usize {
        usize::from(self.slot.is_some())
    }
}

/// Software FFmpeg video decoder for AV1 and HEVC streams.
pub struct VideoDecoder {
    decoder: ff::decoder::Video,
    frame: Video,
    next: Video,
}

impl VideoDecoder {
    pub fn new(codec: Codec) -> Result<Self> {
        init_ffmpeg();
        let found = match codec {
            Codec::Av1 => ff::decoder::find_by_name("libdav1d")
                .or_else(|| ff::decoder::find_by_name("av1"))
                .or_else(|| ff::decoder::find(codec::Id::AV1)),
            Codec::Hevc => ff::decoder::find(codec::Id::HEVC),
        }
        .with_context(|| format!("FFmpeg has no {codec:?} decoder"))?;
        let mut ctx = codec::Context::new_with_codec(found);
        ctx.set_threading(threading::Config {
            kind: threading::Type::Slice,
            count: 0,
        });
        ctx.set_flags(codec::Flags::LOW_DELAY);
        let decoder = ctx.decoder().video().context("open software decoder")?;
        Ok(Self {
            decoder,
            frame: Video::empty(),
            next: Video::empty(),
        })
    }

    /// Feeds one encoded access unit and returns a ref-counted handle to the latest decoded frame.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<OwnedAvFrame>> {
        let packet = ff::Packet::copy(data);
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
                    Err(e) => return Err(e).context("decode frame"),
                },
                Err(e) => return Err(e).context("send packet"),
            }
        }
        loop {
            match self.decoder.receive_frame(&mut self.next) {
                Ok(()) => {
                    std::mem::swap(&mut self.frame, &mut self.next);
                    got = true;
                }
                Err(e) if again(&e) => break,
                Err(e) => return Err(e).context("receive frame"),
            }
        }
        if !got {
            return Ok(None);
        }
        Ok(Some(OwnedAvFrame::clone_from_video(&self.frame)?))
    }
}

pub fn scale_dimensions(src_w: u32, src_h: u32, max_width: Option<u32>) -> Result<(u32, u32)> {
    if src_w == 0 || src_h == 0 {
        bail!("zero-sized source frame");
    }
    match max_width {
        Some(limit) if limit > 0 && src_w > limit => {
            let scaled_h = ((src_h as u64 * limit as u64) / src_w as u64).max(1) as u32;
            Ok((limit, scaled_h))
        }
        _ => Ok((src_w, src_h)),
    }
}

pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Scales/converts `frame` to packed RGB24 and encodes it as JPEG or PNG.
pub fn encode_frame(
    frame: &OwnedAvFrame,
    format: ImageFormat,
    quality: Option<u8>,
    max_width: Option<u32>,
) -> Result<EncodedImage> {
    let src_w = frame.width();
    let src_h = frame.height();
    let (dst_w, dst_h) = scale_dimensions(src_w, src_h, max_width)?;
    let mut scaler = scaling::Context::get(
        frame.format(),
        src_w,
        src_h,
        Pixel::RGB24,
        dst_w,
        dst_h,
        scaling::Flags::BILINEAR,
    )
    .context("create swscale context")?;

    let mut rgb_frame = Video::new(Pixel::RGB24, dst_w, dst_h);
    // SAFETY: `frame.as_ptr()` is a valid decoded frame matching `(src_w, src_h, frame.format())`,
    // and `rgb_frame` is allocated for `(dst_w, dst_h, Pixel::RGB24)`.
    unsafe {
        let src = &*frame.as_ptr();
        let dst = rgb_frame.as_mut_ptr();
        let ret = ffi::sws_scale(
            scaler.as_mut_ptr(),
            src.data.as_ptr() as *const *const u8,
            src.linesize.as_ptr(),
            0,
            src_h as i32,
            (*dst).data.as_mut_ptr(),
            (*dst).linesize.as_mut_ptr(),
        );
        anyhow::ensure!(ret > 0, "sws_scale failed ({ret})");
    }

    let stride = rgb_frame.stride(0);
    let row_bytes = dst_w as usize * 3;
    let src_data = rgb_frame.data(0);
    let mut packed = Vec::with_capacity(row_bytes * dst_h as usize);
    for y in 0..dst_h as usize {
        let start = y * stride;
        packed.extend_from_slice(&src_data[start..start + row_bytes]);
    }
    let bytes = encode_rgb24(&packed, dst_w, dst_h, format, quality)?;
    Ok(EncodedImage {
        bytes,
        width: dst_w,
        height: dst_h,
    })
}

/// Encodes tightly packed RGB24 pixels into JPEG or PNG bytes.
pub fn encode_rgb24(
    rgb: &[u8],
    width: u32,
    height: u32,
    format: ImageFormat,
    quality: Option<u8>,
) -> Result<Vec<u8>> {
    let expected = width as usize * height as usize * 3;
    anyhow::ensure!(
        rgb.len() == expected,
        "expected {expected} RGB24 bytes, got {}",
        rgb.len()
    );
    match format {
        ImageFormat::Jpeg => {
            let q = quality.unwrap_or(80).clamp(1, 100);
            let mut out = Vec::new();
            let encoder = jpeg_encoder::Encoder::new(&mut out, q);
            encoder
                .encode(
                    rgb,
                    width as u16,
                    height as u16,
                    jpeg_encoder::ColorType::Rgb,
                )
                .context("encode jpeg")?;
            Ok(out)
        }
        ImageFormat::Png => {
            let mut out = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut out, width, height);
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().context("write png header")?;
                writer.write_image_data(rgb).context("write png pixels")?;
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_dimensions_preserves_aspect_ratio() {
        assert_eq!(
            scale_dimensions(2560, 1600, Some(1280)).unwrap(),
            (1280, 800)
        );
        assert_eq!(
            scale_dimensions(1280, 800, Some(1920)).unwrap(),
            (1280, 800)
        );
        assert_eq!(scale_dimensions(1280, 800, None).unwrap(), (1280, 800));
        assert!(scale_dimensions(0, 800, None).is_err());
    }

    #[test]
    fn rgb24_encodes_jpeg_and_png_magic_headers() {
        let mut rgb = vec![0u8; 64 * 64 * 3];
        for (i, b) in rgb.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let jpg = encode_rgb24(&rgb, 64, 64, ImageFormat::Jpeg, Some(85)).unwrap();
        assert!(jpg.starts_with(&[0xFF, 0xD8, 0xFF]));

        let png_bytes = encode_rgb24(&rgb, 64, 64, ImageFormat::Png, None).unwrap();
        assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    }

    #[test]
    fn latest_frame_slot_is_bounded_to_one() {
        init_ffmpeg();
        let mut slot = LatestFrameSlot::default();
        assert_eq!(slot.frame_count(), 0);
        for n in 1..=5u32 {
            let v = Video::new(Pixel::RGB24, 16, 16);
            let owned = OwnedAvFrame::clone_from_video(&v).unwrap();
            slot.store(DecodedSnapshot {
                frame: owned,
                frame_number: n,
                capture_us: n as u64 * 100,
            });
            assert_eq!(slot.frame_count(), 1);
            assert_eq!(slot.latest().unwrap().frame_number, n);
        }
    }
}
