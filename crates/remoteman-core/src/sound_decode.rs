//! Decoding the desktop's sound for the Apple apps when it is 5.1 or 7.1: their system Opus
//! decoder (AVAudioConverter) takes mono and stereo only, and turns multistream packets into
//! nothing. Mono and stereo stay with the system's decoder.
//!
//! The samples come out interleaved, in the order `remoteman_audio::Channels` describes
//! (front left, front right, centre, LFE, back left, back right, side left, side right), which
//! is Apple's `kAudioChannelLayoutTag_WAVE_5_1_A` and `kAudioChannelLayoutTag_WAVE_7_1`.

use remoteman_audio::{Channels, Decoder};

/// A decoder for one stream of the desktop's sound.
pub struct SoundDecoder {
    decoder: Decoder,
}

/// A decoder for `channels` channels (6 or 8; 1 and 2 also work), or null for any other count.
#[unsafe(no_mangle)]
pub extern "C" fn rm_sound_decoder_new(channels: u8) -> *mut SoundDecoder {
    match Channels::from_count(channels.into()).map(Decoder::new) {
        Some(Ok(decoder)) => Box::into_raw(Box::new(SoundDecoder { decoder })),
        _ => std::ptr::null_mut(),
    }
}

/// Decode one packet into `out`, which has room for `frames` samples of every channel,
/// interleaved. An empty packet (`len` 0) stands for one that was lost: the decoder makes up
/// `frames` samples to carry on the sound. Returns the samples of each channel written, or -1.
///
/// # Safety
/// `decoder` must come from `rm_sound_decoder_new`; `data` must be readable for `len` bytes;
/// `out` must be writable for `frames` times the channels `f32`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_sound_decoder_decode(decoder: *mut SoundDecoder, data: *const u8, len: usize, out: *mut f32, frames: usize) -> i32 {
    let Some(d) = (unsafe { decoder.as_mut() }) else { return -1 };
    if out.is_null() || frames == 0 {
        return -1;
    }
    let packet = if len == 0 || data.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len) } };
    let count = d.decoder.channels().count();
    let out = unsafe { std::slice::from_raw_parts_mut(out, frames * count) };
    match d.decoder.decode_to_slice(packet, out, false) {
        Ok(n) => i32::try_from(n).unwrap_or(-1),
        Err(_) => -1,
    }
}

/// Forget the sound so far, as before the first packet (after a pause).
///
/// # Safety
/// `decoder` must come from `rm_sound_decoder_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_sound_decoder_reset(decoder: *mut SoundDecoder) {
    if let Some(d) = unsafe { decoder.as_mut() } {
        let _ = d.decoder.reset();
    }
}

/// # Safety
/// `decoder` must come from `rm_sound_decoder_new`, and is not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_sound_decoder_free(decoder: *mut SoundDecoder) {
    if !decoder.is_null() {
        drop(unsafe { Box::from_raw(decoder) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoteman_audio::{Encoder, FRAME_SAMPLES};

    #[test]
    fn decodes_7_1_through_the_c_interface() {
        let mut encoder = Encoder::new(Channels::Surround71).unwrap();
        let decoder = rm_sound_decoder_new(8);
        assert!(!decoder.is_null());
        assert!(rm_sound_decoder_new(3).is_null());
        let frame: Vec<f32> = (0..FRAME_SAMPLES * 8).map(|i| if i % 8 == 6 { 0.3 * ((i / 8) as f32 * 0.1).sin() } else { 0.0 }).collect();
        let mut out = vec![0.0f32; FRAME_SAMPLES * 8];
        for _ in 0..20 {
            let packet = encoder.encode(&frame).unwrap();
            let n = unsafe { rm_sound_decoder_decode(decoder, packet.as_ptr(), packet.len(), out.as_mut_ptr(), FRAME_SAMPLES) };
            assert_eq!(n, FRAME_SAMPLES as i32);
        }
        // Only side left (the seventh) carries anything.
        let level = |c: usize| out.iter().skip(c).step_by(8).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(level(6) > 0.2, "side left {}", level(6));
        for c in [0, 1, 2, 3, 4, 5, 7] {
            assert!(level(c) < 0.02, "channel {c} {}", level(c));
        }
        // A lost packet is made up.
        let n = unsafe { rm_sound_decoder_decode(decoder, std::ptr::null(), 0, out.as_mut_ptr(), FRAME_SAMPLES) };
        assert_eq!(n, FRAME_SAMPLES as i32);
        unsafe {
            rm_sound_decoder_reset(decoder);
            rm_sound_decoder_free(decoder);
        }
    }
}
