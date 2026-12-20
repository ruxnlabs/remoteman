//! Decoding the desktop's sound for the Apple apps when it is 5.1 or 7.1: their system Opus
//! decoder (AVAudioConverter) takes mono and stereo only, and turns multistream packets into
//! nothing. Mono and stereo stay with the system's decoder.
//!
//! The samples come out interleaved, in the order `remoteman_audio::Channels` describes
//! (front left, front right, centre, LFE, back left, back right, side left, side right), which
//! is Apple's `kAudioChannelLayoutTag_WAVE_5_1_A` and `kAudioChannelLayoutTag_WAVE_7_1`.

use std::sync::{
    Mutex, TryLockError,
    atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering},
};

use remoteman_audio::{Channels, Decoder, JITTER_FRAMES, JitterBuffer, JitterStats};
use remoteman_proto::media::{FLAG_RED, FLAG_START};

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

struct AtomicJitterStats {
    target_depth_frames: AtomicU32,
    queued_frames: AtomicU32,
    jitter_us: AtomicU64,
    concealed: AtomicU64,
    red_recovered: AtomicU64,
    dropped: AtomicU64,
    rate_ppm: AtomicI32,
    played: AtomicU64,
}

impl AtomicJitterStats {
    fn from_stats(s: JitterStats) -> Self {
        Self {
            target_depth_frames: AtomicU32::new(s.target_depth_frames),
            queued_frames: AtomicU32::new(s.queued_frames),
            jitter_us: AtomicU64::new(s.jitter_us),
            concealed: AtomicU64::new(s.concealed),
            red_recovered: AtomicU64::new(s.red_recovered),
            dropped: AtomicU64::new(s.dropped),
            rate_ppm: AtomicI32::new(s.rate_ppm),
            played: AtomicU64::new(s.played),
        }
    }

    fn store(&self, s: JitterStats) {
        self.target_depth_frames.store(s.target_depth_frames, Ordering::Relaxed);
        self.queued_frames.store(s.queued_frames, Ordering::Relaxed);
        self.jitter_us.store(s.jitter_us, Ordering::Relaxed);
        self.concealed.store(s.concealed, Ordering::Relaxed);
        self.red_recovered.store(s.red_recovered, Ordering::Relaxed);
        self.dropped.store(s.dropped, Ordering::Relaxed);
        self.rate_ppm.store(s.rate_ppm, Ordering::Relaxed);
        self.played.store(s.played, Ordering::Relaxed);
    }

    fn load(&self) -> RmAudioJitterStats {
        RmAudioJitterStats {
            target_depth_frames: self.target_depth_frames.load(Ordering::Relaxed),
            queued_frames: self.queued_frames.load(Ordering::Relaxed),
            jitter_us: self.jitter_us.load(Ordering::Relaxed),
            concealed: self.concealed.load(Ordering::Relaxed),
            red_recovered: self.red_recovered.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            rate_ppm: self.rate_ppm.load(Ordering::Relaxed),
            played: self.played.load(Ordering::Relaxed),
        }
    }
}

/// Pull-based adaptive audio jitter buffer + Opus decoder + RFC-2198 RED loss recovery +
/// Catmull-Rom micro-resampler, exposed for Apple's CoreAudio render callback.
pub struct AudioJitter {
    inner: Mutex<JitterBuffer>,
    channels: usize,
    stats: AtomicJitterStats,
}

/// Live playout telemetry and cumulative counters from [`AudioJitter`].
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RmAudioJitterStats {
    pub target_depth_frames: u32,
    pub queued_frames: u32,
    pub jitter_us: u64,
    pub concealed: u64,
    pub red_recovered: u64,
    pub dropped: u64,
    pub rate_ppm: i32,
    pub played: u64,
}

/// Create a pull-based audio jitter buffer for `channels` (1, 2, 6, or 8) with minimum playout
/// depth `min_depth_frames` (10 ms frames; 0 uses the default depth of 2 frames / 20 ms).
/// Returns null for unsupported channel counts or decoder initialization errors.
#[unsafe(no_mangle)]
pub extern "C" fn rm_audio_jitter_new(channels: u8, min_depth_frames: u32) -> *mut AudioJitter {
    let Some(ch) = Channels::from_count(usize::from(channels)) else {
        return std::ptr::null_mut();
    };
    let depth = if min_depth_frames == 0 {
        JITTER_FRAMES
    } else {
        min_depth_frames as usize
    };
    match JitterBuffer::new(ch, depth) {
        Ok(jb) => {
            let initial = jb.stats();
            Box::into_raw(Box::new(AudioJitter {
                inner: Mutex::new(jb),
                channels: ch.count(),
                stats: AtomicJitterStats::from_stats(initial),
            }))
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// Push one received audio packet into `jb`. `flags` is the wire header flags byte
/// (`bit 0 = FLAG_START`, `bit 1 = FLAG_RED`); `arrival_us` is a monotonic arrival timestamp
/// in microseconds.
///
/// # Safety
/// `jb` must come from `rm_audio_jitter_new` (or be null); `data` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_audio_jitter_push(
    jb: *mut AudioJitter,
    seq: u32,
    flags: u8,
    data: *const u8,
    len: usize,
    arrival_us: u64,
) {
    let Some(jb) = (unsafe { jb.as_ref() }) else {
        return;
    };
    let payload = if len == 0 || data.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `data` is readable for `len` bytes.
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    let start = (flags & FLAG_START) != 0;
    let is_red = (flags & FLAG_RED) != 0;
    if let Ok(mut guard) = jb.inner.lock() {
        guard.push_packet(seq, start, payload, is_red, arrival_us);
        jb.stats.store(guard.stats());
    }
}

/// Pull `frames` frames per channel of interleaved `f32` audio into `out` (length
/// `frames * channels`). Real-time safe: uses `try_lock()` with up to 2 brief yields so the
/// CoreAudio render thread never suffers unbounded mutex blocking; falls back to smooth
/// zero-fill if still contended. Returns frames written (0 on null/invalid args or poison).
///
/// # Safety
/// `jb` must come from `rm_audio_jitter_new` (or be null); `out` must be writable for
/// `frames * channels` `f32`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_audio_jitter_pull(jb: *mut AudioJitter, out: *mut f32, frames: usize) -> usize {
    if out.is_null() || frames == 0 {
        return 0;
    }
    let Some(jb) = (unsafe { jb.as_ref() }) else {
        return 0;
    };
    let Some(samples) = frames.checked_mul(jb.channels) else {
        return 0;
    };
    // SAFETY: caller guarantees `out` is writable for `frames * jb.channels` `f32` values.
    let slice = unsafe { std::slice::from_raw_parts_mut(out, samples) };
    for attempt in 0..3 {
        match jb.inner.try_lock() {
            Ok(mut guard) => {
                guard.pull(slice);
                jb.stats.store(guard.stats());
                return frames;
            }
            Err(TryLockError::WouldBlock) => {
                if attempt < 2 {
                    std::thread::yield_now();
                }
            }
            Err(TryLockError::Poisoned(_)) => {
                slice.fill(0.0);
                return 0;
            }
        }
    }
    slice.fill(0.0);
    frames
}

/// Snapshot live jitter buffer statistics into `out` via lock-free atomics (never contends
/// with the CoreAudio render thread).
///
/// # Safety
/// `jb` must come from `rm_audio_jitter_new` (or be null); `out` must be writable (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_audio_jitter_get_stats(jb: *const AudioJitter, out: *mut RmAudioJitterStats) {
    if out.is_null() {
        return;
    }
    let stats = match unsafe { jb.as_ref() } {
        Some(jb) => jb.stats.load(),
        None => RmAudioJitterStats::default(),
    };
    // SAFETY: caller guarantees `out` is writable.
    unsafe { *out = stats };
}

/// Reset queued audio, resampler phase, jitter estimates, and Opus decoder state.
///
/// # Safety
/// `jb` must come from `rm_audio_jitter_new` (or be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_audio_jitter_reset(jb: *mut AudioJitter) {
    if let Some(jb) = unsafe { jb.as_ref() }
        && let Ok(mut guard) = jb.inner.lock()
    {
        guard.reset();
        jb.stats.store(guard.stats());
    }
}

/// Free a jitter buffer created by `rm_audio_jitter_new`. Null is a no-op.
///
/// # Safety
/// `jb` must come from `rm_audio_jitter_new` and not be used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_audio_jitter_free(jb: *mut AudioJitter) {
    if !jb.is_null() {
        drop(unsafe { Box::from_raw(jb) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoteman_audio::{Encoder, FRAME_SAMPLES, FRAME_US, red::RedPacker};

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

    fn run_jitter_red_recovery(channels: Channels, active_ch: usize) {
        let ch_count = channels.count();
        let mut encoder = Encoder::new(channels).unwrap();
        let mut packer = RedPacker::default();
        let jb = rm_audio_jitter_new(ch_count as u8, 2);
        assert!(!jb.is_null(), "expected valid jitter buffer for {ch_count} channels");

        // Encode 30 continuous 10 ms frames of a 440 Hz sine on `active_ch`.
        let total = 30u32;
        let mut encoded = Vec::with_capacity(total as usize);
        for f in 0..total {
            let mut pcm = vec![0.0f32; FRAME_SAMPLES * ch_count];
            for s in 0..FRAME_SAMPLES {
                let t = (f as usize * FRAME_SAMPLES + s) as f32 / 48_000.0;
                pcm[s * ch_count + active_ch] = 0.4 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
            }
            encoded.push(encoder.encode(&pcm).unwrap());
        }

        // Pack with RFC-2198 RED, then drop isolated packets seq 5, 11, 17, 23 while pulling
        // once per 10 ms once the initial 2-frame prefill is queued.
        let mut out = vec![0.0f32; FRAME_SAMPLES * ch_count];
        let mut peak_active = 0.0f32;
        let mut peak_quiet = 0.0f32;
        let drop_seqs = [5u32, 11, 17, 23];

        for seq in 0..total {
            let (wire, is_red) = packer.pack(seq, &encoded[seq as usize], true);
            if !drop_seqs.contains(&seq) {
                let mut flags = 0u8;
                if seq == 0 {
                    flags |= FLAG_START;
                }
                if is_red {
                    flags |= FLAG_RED;
                }
                let arrival_us = u64::from(seq) * FRAME_US;
                unsafe {
                    rm_audio_jitter_push(jb, seq, flags, wire.as_ptr(), wire.len(), arrival_us);
                }
            }
            if seq >= 1 {
                let written = unsafe { rm_audio_jitter_pull(jb, out.as_mut_ptr(), FRAME_SAMPLES) };
                assert_eq!(written, FRAME_SAMPLES);
                if seq >= 8 {
                    for s in 0..FRAME_SAMPLES {
                        for c in 0..ch_count {
                            let v = out[s * ch_count + c].abs();
                            if c == active_ch {
                                peak_active = peak_active.max(v);
                            } else {
                                peak_quiet = peak_quiet.max(v);
                            }
                        }
                    }
                }
            }
        }
        // Drain the final buffered frame (leaving 0 over-pulls past end-of-stream).
        let written = unsafe { rm_audio_jitter_pull(jb, out.as_mut_ptr(), FRAME_SAMPLES) };
        assert_eq!(written, FRAME_SAMPLES);

        let mut stats = RmAudioJitterStats::default();
        unsafe { rm_audio_jitter_get_stats(jb, &mut stats) };
        assert_eq!(stats.concealed, 0, "RED must recover all isolated drops without PLC ({ch_count} ch): {stats:?}");
        assert_eq!(stats.red_recovered, drop_seqs.len() as u64, "expected all dropped packets recovered via RED ({ch_count} ch): {stats:?}");
        assert_eq!(stats.played, u64::from(total), "all frames should decode cleanly ({ch_count} ch): {stats:?}");
        assert!(peak_active > 0.25, "active channel {active_ch} too quiet: {peak_active}");
        assert!(peak_quiet < 0.03, "non-active channel leaked: {peak_quiet}");

        unsafe {
            rm_audio_jitter_reset(jb);
            rm_audio_jitter_get_stats(jb, &mut stats);
            assert_eq!(stats.queued_frames, 0);
            rm_audio_jitter_free(jb);
        }
    }

    #[test]
    fn audio_jitter_ffi_recovers_stereo_and_5_1_red_loss_and_handles_nulls() {
        // Unsupported channel counts return null; null handles never crash.
        assert!(rm_audio_jitter_new(0, 2).is_null());
        assert!(rm_audio_jitter_new(3, 2).is_null());
        assert!(rm_audio_jitter_new(5, 2).is_null());
        let mut buf = [1.0f32; 16];
        let mut stats = RmAudioJitterStats { played: 99, ..Default::default() };
        unsafe {
            rm_audio_jitter_push(std::ptr::null_mut(), 0, FLAG_START, buf.as_ptr().cast(), 4, 0);
            assert_eq!(rm_audio_jitter_pull(std::ptr::null_mut(), buf.as_mut_ptr(), 8), 0);
            rm_audio_jitter_get_stats(std::ptr::null(), &mut stats);
            assert_eq!(stats, RmAudioJitterStats::default());
            rm_audio_jitter_reset(std::ptr::null_mut());
            rm_audio_jitter_free(std::ptr::null_mut());
        }

        // Verify mono, stereo, 5.1, and 7.1 instantiation, plus full RED loss recovery on stereo & 5.1.
        for ch in [1u8, 2, 6, 8] {
            let jb = rm_audio_jitter_new(ch, 0);
            assert!(!jb.is_null(), "channel count {ch} should be supported");
            unsafe { rm_audio_jitter_free(jb) };
        }
        run_jitter_red_recovery(Channels::Stereo, 1);
        run_jitter_red_recovery(Channels::Surround51, 2);
    }

    #[test]
    fn audio_jitter_pull_and_stats_never_block_when_mutex_is_held() {
        let jb = rm_audio_jitter_new(2, 2);
        assert!(!jb.is_null());

        // Hold the inner mutex deliberately on the current thread to simulate contention.
        let guard = unsafe { &*jb }.inner.lock().unwrap();

        let mut out = [1.0f32; 16];
        let written = unsafe { rm_audio_jitter_pull(jb, out.as_mut_ptr(), 8) };
        assert_eq!(written, 8);
        assert!(out.iter().all(|&s| s == 0.0), "contended pull must zero-fill output");

        let mut stats = RmAudioJitterStats::default();
        unsafe { rm_audio_jitter_get_stats(jb, &mut stats) };
        assert_eq!(stats.target_depth_frames, 2);

        drop(guard);
        unsafe { rm_audio_jitter_free(jb) };
    }
}
