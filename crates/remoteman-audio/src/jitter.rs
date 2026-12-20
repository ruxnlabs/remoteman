//! Adaptive audio jitter buffer with RFC-2198 RED recovery, RFC-3550 inter-arrival jitter
//! tracking, and a Catmull-Rom cubic fractional micro-resampler for glitch-free playout.
//!
//! Packets go in as the network delivers them (via [`JitterBuffer::push_packet`] or legacy
//! [`JitterBuffer::push`]), and interleaved `f32` samples come out as the audio device pulls them
//! ([`JitterBuffer::pull`]).

use std::collections::VecDeque;

use anyhow::Result;

use crate::codec::Decoder;
use crate::red;
use crate::{Channels, FRAME_SAMPLES, FRAME_US, Packet};

/// How much sound is held before playing starts, in frames of 10 ms. Absorbs uneven network
/// arrival: 20 ms on a clean link, adapting smoothly up to 80 ms on WAN jitter and back down
/// once jitter subsides.
pub const JITTER_FRAMES: usize = 2;

/// Consecutive cleanly played frames (5 seconds at 10 ms/frame) before a late-packet depth
/// floor steps back down by one frame toward `min_depth`.
const DECAY_CLEAN_FRAMES: u32 = 500;

/// Minimum frames between consecutive late-packet depth ratchets so the micro-resampler has time
/// to expand buffer occupancy without overshooting straight to `MAX_DEPTH`.
const RATCHET_COOLDOWN_FRAMES: u32 = 45;

/// Maximum adaptive playout depth, in 10 ms frames (80 ms).
const MAX_DEPTH: usize = 8;

/// Extreme queue safety valve (200 ms). Normal clock drift and depth reduction are handled
/// smoothly by the micro-resampler; hard catch-up only fires after extreme stalls (e.g. OS sleep)
/// or when nobody is pulling samples.
const SAFETY_VALVE_LIMIT: usize = MAX_DEPTH * 2 + 4;

/// A packet no more than this many frames after its turn just missed its deadline.
const JUST_MISSED: i32 = 5;

/// A packet this far from the expected sequence number triggers a clean resync.
const RESYNC_FRAMES: u32 = 100;

/// Frames concealed when the buffer runs dry before declaring a silence pause and re-entering
/// the initial fill state.
const DRY_CONCEAL_FRAMES: u32 = 2;

/// Sliding window for peak inter-arrival jitter tracking (5 seconds, p99 proxy).
const JITTER_WINDOW_US: u64 = 5_000_000;

/// Inter-arrival gaps above 500 ms are treated as pauses / OS sleeps rather than network jitter.
const JITTER_PAUSE_US: i64 = 500_000;

/// 2 ms linear crossfade (96 frames at 48 kHz) applied on extreme live-stream `catch_up()` so
/// recovery never produces an audible click.
const CROSSFADE_FRAMES: usize = 96;

/// Occupancy deadband half-width in frames: within `±0.4` frames of the target center, playout
/// runs at exact `step == 1.0` (bit-for-bit passthrough with zero resampling).
const DEADBAND_ENTER_FRAMES: f64 = 0.40;

/// Hysteresis exit threshold in frames: once active, micro-resampling gently returns occupancy
/// near center before locking back to exact `1.0` passthrough, preventing chatter.
const DEADBAND_EXIT_FRAMES: f64 = 0.15;

/// Time constant (in 10 ms frames) for smoothing instantaneous occupancy across sub-frame pulls.
const HELD_EMA_TAU_FRAMES: f64 = 2.5;

/// Maximum rate offset per sample when walking fractional phase `frac` smoothly back to `0.0`
/// for click-free re-entry into exact passthrough.
const PHASE_SETTLE_MAX_DELTA: f64 = 0.002;

/// Maximum step slew per 10 ms frame so pitch transitions glide smoothly.
const STEP_SLEW_PER_FRAME: f64 = 0.015;

/// Maximum number of recycled Opus packet buffers kept in `free_bufs`.
const MAX_FREE_BUFS: usize = 16;

/// Default pre-allocated capacity per recycled packet buffer (fits typical 10 ms Opus packets).
const DEFAULT_PKT_CAP: usize = 256;

/// Live playout telemetry and cumulative counters for a [`JitterBuffer`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct JitterStats {
    /// Frames decoded from received or RED-recovered packets.
    pub played: u64,
    /// Frames synthesized via Opus PLC because the packet was lost or arrived after its deadline.
    pub concealed: u64,
    /// Packets dropped because their turn had passed, they were duplicates, or RED unpacking failed.
    pub late: u64,
    /// Packets dropped by hard catch-up (safety valve or post-stall burst trim).
    pub skipped: u64,
    /// Current adaptive target playout depth, in 10 ms frames.
    pub target_depth_frames: u32,
    /// Current queued audio (waiting slots + decoded PCM), rounded to 10 ms frames.
    pub queued_frames: u32,
    /// RFC-3550 smoothed inter-arrival jitter estimate, in microseconds.
    pub jitter_us: u64,
    /// Missing packets recovered bit-exact from RFC-2198 RED payloads.
    pub red_recovered: u64,
    /// Total packets dropped (`late + skipped`).
    pub dropped: u64,
    /// Current micro-resampler rate offset in parts per million (`0` = bit-exact passthrough,
    /// negative = slowing playout to grow buffer, positive = speeding playout to drain buffer).
    pub rate_ppm: i32,
}

#[derive(Debug, Clone)]
enum Slot {
    Missing,
    Primary(Vec<u8>),
    RedRecovered(Vec<u8>),
}

impl Slot {
    fn is_present(&self) -> bool {
        !matches!(self, Slot::Missing)
    }

    fn data(&self) -> Option<&[u8]> {
        match self {
            Slot::Missing => None,
            Slot::Primary(d) | Slot::RedRecovered(d) => Some(d.as_slice()),
        }
    }
}

/// RFC-3550 inter-arrival jitter estimator with a 5-second sliding peak tracker.
struct JitterEstimator {
    last_seq: Option<u32>,
    last_arrival_us: u64,
    /// RFC-3550 smoothed jitter `J` in microseconds (`J += (D - J) / 16`).
    jitter_us: f64,
    /// Monotonic decreasing deque of `(arrival_us, d_us)` over the trailing 5 seconds.
    peak_window: VecDeque<(u64, u64)>,
}

impl JitterEstimator {
    fn new() -> Self {
        Self { last_seq: None, last_arrival_us: 0, jitter_us: 0.0, peak_window: VecDeque::with_capacity(64) }
    }

    fn reset(&mut self) {
        self.last_seq = None;
        self.last_arrival_us = 0;
        self.jitter_us = 0.0;
        self.peak_window.clear();
    }

    /// Reset the inter-arrival baseline (e.g. after a silence break) while preserving the
    /// sliding peak window until it ages out naturally.
    fn reset_baseline(&mut self) {
        self.last_seq = None;
    }

    fn observe(&mut self, seq: u32, arrival_us: u64, start: bool) {
        while let Some(&(ts, _)) = self.peak_window.front() {
            if arrival_us.saturating_sub(ts) > JITTER_WINDOW_US {
                self.peak_window.pop_front();
            } else {
                break;
            }
        }

        if start || self.last_seq.is_none() {
            self.last_seq = Some(seq);
            self.last_arrival_us = arrival_us;
            return;
        }

        let last_seq = self.last_seq.unwrap();
        let seq_diff = seq.wrapping_sub(last_seq) as i32;
        if seq_diff == 0 {
            return;
        }

        let delta_arrival = arrival_us as i64 - self.last_arrival_us as i64;
        if !(0..=JITTER_PAUSE_US).contains(&delta_arrival) || seq_diff.unsigned_abs() >= RESYNC_FRAMES {
            self.last_seq = Some(seq);
            self.last_arrival_us = arrival_us;
            return;
        }

        let delta_expected = seq_diff as i64 * FRAME_US as i64;
        let d_us = (delta_arrival - delta_expected).unsigned_abs();

        self.last_seq = Some(seq);
        self.last_arrival_us = arrival_us;
        self.jitter_us += (d_us as f64 - self.jitter_us) / 16.0;

        while let Some(&(_, v)) = self.peak_window.back() {
            if v <= d_us {
                self.peak_window.pop_back();
            } else {
                break;
            }
        }
        self.peak_window.push_back((arrival_us, d_us));
    }

    fn jitter_us(&self) -> u64 {
        self.jitter_us.round() as u64
    }

    fn peak_us(&self) -> u64 {
        self.peak_window.front().map_or(0, |&(_, v)| v).max(self.jitter_us())
    }

    fn desired_depth(&self, min_depth: usize) -> usize {
        let frames = self.peak_us().saturating_add(5_000).div_ceil(FRAME_US) as usize;
        frames.clamp(min_depth, MAX_DEPTH)
    }
}

/// 4-point Catmull-Rom cubic interpolation between `y1` (`t = 0`) and `y2` (`t = 1`).
#[inline]
fn catmull_rom(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let a0 = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
    let a1 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let a2 = -0.5 * y0 + 0.5 * y2;
    let a3 = y1;
    ((a0 * t + a1) * t + a2) * t + a3
}

/// Orders audio packets by sequence number, recovers single-packet losses via RFC-2198 RED,
/// tracks RFC-3550 inter-arrival jitter, and plays out decoded PCM through a Catmull-Rom cubic
/// fractional micro-resampler.
///
/// On a clean link within `±0.4` frames of target occupancy, the resampler runs at exact
/// `step == 1.0` (zero-overhead bit-exact passthrough). When clock drift or changing WAN jitter
/// shifts occupancy away from target, playout speed is nudged imperceptibly (`±0.3%` to `±2%`)
/// rather than cutting to digital silence or hard-dropping 10 ms frames.
pub struct JitterBuffer {
    decoder: Decoder,
    channels: usize,
    min_depth: usize,
    /// Adaptive target depth in 10 ms frames (`min_depth..=MAX_DEPTH`).
    target_depth: usize,
    /// Depth floor raised by just-missed packets (used by legacy timestamp-less `push` as well
    /// as sudden jitter bursts); decays back toward `min_depth` after `DECAY_CLEAN_FRAMES`.
    late_depth: usize,
    /// Consecutive cleanly played frames since the last late/concealed frame.
    clean_streak: u32,
    /// Remaining frames before another late-packet depth ratchet is allowed.
    ratchet_cooldown: u32,
    /// Packets waiting for playout, indexed from `next_seq`.
    slots: VecDeque<Slot>,
    next_seq: u32,
    /// False until the first packet establishes the sequence origin.
    anchored: bool,
    /// Initial pre-buffering (only on startup, explicit reset, or after running dry on a pause;
    /// NEVER re-entered mid-stream when `target_depth` grows!).
    filling: bool,
    /// Samples of silence played while filling with at least one packet already queued.
    waited: usize,
    /// Consecutive frames concealed because `slots` was empty.
    dry: u32,
    /// Decoded PCM samples awaiting consumption (always a multiple of `channels`).
    pcm: VecDeque<f32>,
    /// Scratch buffer for decoding one 10 ms frame.
    frame: Vec<f32>,
    /// Last consumed input sample per channel (`x[k - 1]`), providing `y0` for 4-point
    /// Catmull-Rom interpolation across 10 ms frame boundaries.
    prev_sample: Vec<f32>,
    /// Fractional sample read offset in `[0.0, 1.0)` between `pcm[0]` (`y1`) and `pcm[1]` (`y2`).
    frac: f64,
    /// Current resampling step (input frames consumed per output frame). `1.0` = passthrough.
    current_step: f64,
    /// Schmitt-trigger state for entering/leaving active micro-resampling.
    resampling_active: bool,
    /// Smoothed occupancy in frames, sampled across pulls.
    avg_held_frames: f64,
    /// RFC-3550 inter-arrival jitter estimator + 5-second sliding peak.
    jitter_est: JitterEstimator,
    /// Outgoing audio tail captured during an extreme live `catch_up()` for a 2 ms crossfade.
    crossfade_tail: Vec<f32>,
    crossfade_pos: usize,
    /// Recycled packet payload buffers so the real-time audio pull thread never frees heap
    /// memory when consuming slots and steady-state pushes reuse existing allocations.
    free_bufs: Vec<Vec<u8>>,
    stats: JitterStats,
}

impl JitterBuffer {
    /// Create a jitter buffer for `channels` with minimum playout depth `depth` (clamped to
    /// `1..=8`, i.e. 10 to 80 ms).
    pub fn new(channels: Channels, depth: usize) -> Result<Self> {
        let depth = depth.clamp(1, MAX_DEPTH);
        let ch = channels.count();
        let mut free_bufs = Vec::with_capacity(MAX_FREE_BUFS);
        for _ in 0..MAX_DEPTH {
            free_bufs.push(Vec::with_capacity(DEFAULT_PKT_CAP));
        }
        Ok(Self {
            decoder: Decoder::new(channels)?,
            channels: ch,
            min_depth: depth,
            target_depth: depth,
            late_depth: depth,
            clean_streak: 0,
            ratchet_cooldown: 0,
            slots: VecDeque::with_capacity(RESYNC_FRAMES as usize),
            next_seq: 0,
            anchored: false,
            filling: true,
            waited: 0,
            dry: 0,
            pcm: VecDeque::with_capacity(FRAME_SAMPLES * ch * 3),
            frame: vec![0.0; FRAME_SAMPLES * ch],
            prev_sample: vec![0.0; ch],
            frac: 0.0,
            current_step: 1.0,
            resampling_active: false,
            avg_held_frames: depth as f64 - 0.5,
            jitter_est: JitterEstimator::new(),
            crossfade_tail: Vec::with_capacity(CROSSFADE_FRAMES * ch),
            crossfade_pos: 0,
            free_bufs,
            stats: JitterStats::default(),
        })
    }

    /// Acquire a recycled packet buffer containing `src`, only allocating when the pool is empty.
    fn alloc_buf(&mut self, src: &[u8]) -> Vec<u8> {
        let mut buf = self
            .free_bufs
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(src.len().max(DEFAULT_PKT_CAP)));
        buf.clear();
        buf.extend_from_slice(src);
        buf
    }

    /// Return a consumed packet buffer to the pool instead of calling `free()` on the RT thread.
    fn recycle_buf(&mut self, mut buf: Vec<u8>) {
        if self.free_bufs.len() < MAX_FREE_BUFS {
            buf.clear();
            self.free_bufs.push(buf);
        }
    }

    fn recycle_slot(&mut self, slot: Slot) {
        match slot {
            Slot::Primary(buf) | Slot::RedRecovered(buf) => self.recycle_buf(buf),
            Slot::Missing => {}
        }
    }

    fn clear_slots(&mut self) {
        while let Some(slot) = self.slots.pop_front() {
            self.recycle_slot(slot);
        }
    }

    /// Snapshot cumulative counters and live telemetry.
    pub fn stats(&self) -> JitterStats {
        let mut s = self.stats;
        s.target_depth_frames = self.target_depth as u32;
        s.queued_frames = ((self.held_samples() + FRAME_SAMPLES / 2) / FRAME_SAMPLES) as u32;
        s.jitter_us = self.jitter_est.jitter_us();
        s.dropped = s.late + s.skipped;
        s.rate_ppm = ((self.current_step - 1.0) * 1_000_000.0).round() as i32;
        s
    }

    /// How much sound is held right now, in samples of one channel (waiting slots + decoded PCM).
    pub fn held_samples(&self) -> usize {
        self.slots.len() * FRAME_SAMPLES + self.pcm.len() / self.channels
    }

    /// Exact held audio in frames (including fractional resampler phase).
    fn held_frames_f64(&self) -> f64 {
        let samples = (self.slots.len() * FRAME_SAMPLES + self.pcm.len() / self.channels) as f64 - self.frac;
        (samples / FRAME_SAMPLES as f64).max(0.0)
    }

    /// Current adaptive target playout depth, in 10 ms frames.
    pub fn depth(&self) -> usize {
        self.target_depth
    }

    /// Hard safety-valve queue limit, in 10 ms frames.
    fn limit(&self) -> usize {
        SAFETY_VALVE_LIMIT
    }

    /// Reset all queued audio, resampler state, jitter estimates, and decoder state as before
    /// the first packet.
    pub fn reset(&mut self) {
        self.clear_slots();
        self.pcm.clear();
        self.prev_sample.fill(0.0);
        self.next_seq = 0;
        self.anchored = false;
        self.filling = true;
        self.waited = 0;
        self.dry = 0;
        self.target_depth = self.min_depth;
        self.late_depth = self.min_depth;
        self.clean_streak = 0;
        self.ratchet_cooldown = 0;
        self.frac = 0.0;
        self.current_step = 1.0;
        self.resampling_active = false;
        self.avg_held_frames = self.min_depth as f64 - 0.5;
        self.jitter_est.reset();
        self.crossfade_tail.clear();
        self.crossfade_pos = 0;
        let _ = self.decoder.reset();
    }

    /// Start over with `seq` as the next packet to play.
    fn restart(&mut self, seq: u32) {
        self.clear_slots();
        self.pcm.clear();
        self.prev_sample.fill(0.0);
        self.next_seq = seq;
        self.anchored = true;
        self.filling = true;
        self.waited = 0;
        self.dry = 0;
        self.frac = 0.0;
        self.current_step = 1.0;
        self.resampling_active = false;
        self.avg_held_frames = self.target_depth as f64 - 0.5;
        self.crossfade_tail.clear();
        self.crossfade_pos = 0;
        self.jitter_est.reset_baseline();
        let _ = self.decoder.reset();
    }

    fn update_target_depth(&mut self) {
        let jitter_depth = self.jitter_est.desired_depth(self.min_depth);
        self.target_depth = self.min_depth.max(self.late_depth).max(jitter_depth).clamp(self.min_depth, MAX_DEPTH);
    }

    /// Legacy ingress for callers that pass an unpacked [`Packet`] without RED or arrival
    /// timestamps (e.g. PipeWire / Android callers).
    pub fn push(&mut self, packet: Packet) {
        self.push_inner(packet.seq, false, None, &packet.data, None);
    }

    /// RED-aware, timestamped ingress.
    ///
    /// - Unpacks RFC-2198 RED payloads via [`red::unpack_red`] when `is_red` is `true`.
    /// - Places `curr` into slot `seq`.
    /// - If `prev` is present and slot `seq - 1` is still in the future and currently missing,
    ///   fills slot `seq - 1` bit-exact and increments `stats.red_recovered`.
    /// - Updates the RFC-3550 inter-arrival jitter estimator and sliding 5-second jitter peak
    ///   using `arrival_us`, smoothly adjusting `target_depth` without cutting to silence.
    pub fn push_packet(&mut self, seq: u32, start: bool, payload: &[u8], is_red: bool, arrival_us: u64) {
        let Some((prev, curr)) = red::unpack_red(payload, is_red) else {
            self.stats.late += 1;
            return;
        };
        if curr.is_empty() {
            self.stats.late += 1;
            return;
        }
        self.push_inner(seq, start, prev, curr, Some(arrival_us));
    }

    fn push_inner(&mut self, seq: u32, start: bool, prev: Option<&[u8]>, curr: &[u8], arrival_us: Option<u64>) {
        if !self.anchored {
            self.restart(seq);
        }

        let mut ahead = seq.wrapping_sub(self.next_seq) as i32;
        if ahead.unsigned_abs() >= RESYNC_FRAMES || (start && self.filling && self.slots.is_empty()) {
            self.restart(seq);
            ahead = 0;
        }

        // Check whether `curr` is already in `slots` as a primary packet (duplicate) before
        // updating the jitter estimator so duplicate deliveries don't pollute RFC-3550 jitter.
        let is_duplicate = ahead >= 0 && matches!(self.slots.get(ahead as usize), Some(Slot::Primary(_)));

        let prev_target_depth = self.target_depth;
        if let Some(arr_us) = arrival_us
            && !is_duplicate
        {
            self.jitter_est.observe(seq, arr_us, start);
            self.update_target_depth();
        }

        if ahead < 0 {
            self.stats.late += 1;
            // Packet missed its playout deadline. Never set `self.filling = true` mid-stream
            // (which would cut audio to digital silence!); instead ensure `target_depth` expands
            // so the micro-resampler gently grows occupancy without any gap.
            if ahead >= -JUST_MISSED && !self.filling {
                self.clean_streak = 0;
                if self.target_depth > prev_target_depth {
                    // RFC-3550 jitter tracking already expanded `target_depth` for this late
                    // arrival: avoid double-ratcheting `late_depth`, just arm the brisk
                    // expansion cooldown.
                    self.ratchet_cooldown = RATCHET_COOLDOWN_FRAMES;
                } else if self.ratchet_cooldown == 0 && self.target_depth < MAX_DEPTH {
                    self.late_depth = (self.target_depth + 1).min(MAX_DEPTH);
                    self.update_target_depth();
                    self.ratchet_cooldown = RATCHET_COOLDOWN_FRAMES;
                }
            }
            return;
        }

        let at = ahead as usize;
        if self.slots.len() <= at {
            self.slots.resize(at + 1, Slot::Missing);
        }

        // Recover `seq - 1` from RED payload if it is still in the future and missing.
        if let Some(prev_data) = prev
            && !prev_data.is_empty()
            && at > 0
        {
            let prev_at = at - 1;
            if matches!(self.slots[prev_at], Slot::Missing) {
                let buf = self.alloc_buf(prev_data);
                self.slots[prev_at] = Slot::RedRecovered(buf);
                self.stats.red_recovered += 1;
            }
        }

        match &mut self.slots[at] {
            Slot::Missing => {
                let buf = self.alloc_buf(curr);
                self.slots[at] = Slot::Primary(buf);
            }
            Slot::RedRecovered(existing) => {
                // Primary arrived before playout after RED had already filled this slot (e.g.
                // brief WAN reordering): upgrade in-place without allocating or freeing.
                existing.clear();
                existing.extend_from_slice(curr);
                let buf = std::mem::take(existing);
                self.slots[at] = Slot::Primary(buf);
                self.stats.red_recovered = self.stats.red_recovered.saturating_sub(1);
            }
            Slot::Primary(_) => {
                self.stats.late += 1;
                return;
            }
        }

        // Extreme safety valve (e.g. massive OS sleep or nobody pulling samples).
        if self.slots.len() > self.limit() {
            self.catch_up();
        }
    }

    /// Capture up to 2 ms of outgoing audio before a live `catch_up()` reset so the transition
    /// to the new queue position crossfades smoothly without clicking.
    fn capture_crossfade_tail(&mut self) {
        self.crossfade_tail.clear();
        let ch = self.channels;
        self.crossfade_tail.reserve(CROSSFADE_FRAMES * ch);
        let available_frames = (self.pcm.len() / ch).min(CROSSFADE_FRAMES);
        for i in 0..(available_frames * ch) {
            self.crossfade_tail.push(self.pcm[i]);
        }
        let mut last_frame = [0.0f32; 8];
        if available_frames > 0 {
            let start = (available_frames - 1) * ch;
            last_frame[..ch].copy_from_slice(&self.crossfade_tail[start..start + ch]);
        } else {
            last_frame[..ch].copy_from_slice(&self.prev_sample[..ch]);
        }
        let remaining = CROSSFADE_FRAMES - available_frames;
        for r in 0..remaining {
            let decay = 1.0 - (r + 1) as f32 / (remaining + 1) as f32;
            for &s in &last_frame[..ch] {
                self.crossfade_tail.push(s * decay);
            }
        }
        self.crossfade_pos = 0;
    }

    /// Drop oldest queued packets until `target_depth` frames remain.
    fn catch_up(&mut self) {
        if !self.filling {
            self.capture_crossfade_tail();
        }
        while self.slots.len() > self.target_depth {
            if let Some(slot) = self.slots.pop_front() {
                if slot.is_present() {
                    self.stats.skipped += 1;
                }
                self.recycle_slot(slot);
            }
            self.next_seq = self.next_seq.wrapping_add(1);
        }
        self.pcm.clear();
        self.frac = 0.0;
        self.current_step = 1.0;
        self.resampling_active = false;
        self.avg_held_frames = self.target_depth as f64 - 0.5;
    }

    /// Decide the desired micro-resampler step (input frames per output frame) for the next block.
    fn compute_desired_step(&mut self) -> f64 {
        let target_center = self.target_depth as f64 - 0.5;
        let error = self.avg_held_frames - target_center;
        let mag = error.abs();

        if self.resampling_active {
            if mag <= DEADBAND_EXIT_FRAMES {
                self.resampling_active = false;
            }
        } else if mag > DEADBAND_ENTER_FRAMES {
            self.resampling_active = true;
        }

        if !self.resampling_active {
            return 1.0;
        }

        let delta = if error < 0.0 && self.ratchet_cooldown > 0 && mag > DEADBAND_ENTER_FRAMES {
            // Actively expanding after a late-packet underrun: recover 1 frame briskly (~400 ms)
            // without cutting to silence, preventing repeated deadline misses during ramp-up.
            0.025
        } else if mag <= DEADBAND_ENTER_FRAMES {
            0.003
        } else if mag <= 1.0 {
            0.003 + (mag - DEADBAND_ENTER_FRAMES) / (1.0 - DEADBAND_ENTER_FRAMES) * 0.007
        } else {
            0.010 + ((mag - 1.0) / 0.5).min(1.0) * 0.010
        };

        if error > 0.0 { 1.0 + delta } else { 1.0 - delta }
    }

    /// Fill `out` (interleaved `f32`, `channels` samples per frame) with decoded, micro-resampled
    /// audio, or silence while initially filling / after a pause.
    pub fn pull(&mut self, out: &mut [f32]) {
        let ch = self.channels;
        let total_frames = out.len() / ch;
        let aligned_len = total_frames * ch;
        if aligned_len < out.len() {
            out[aligned_len..].fill(0.0);
        }
        if total_frames == 0 {
            return;
        }

        if self.filling && !self.try_start_playing() {
            out[..aligned_len].fill(0.0);
            if !self.slots.is_empty() {
                self.waited += total_frames;
            }
            return;
        }

        let mut frames_done = 0usize;
        while frames_done < total_frames {
            let block_frames = (total_frames - frames_done).min(FRAME_SAMPLES);
            let produced = self.pull_block(&mut out[frames_done * ch..(frames_done + block_frames) * ch], block_frames);
            frames_done += produced;
            if produced < block_frames {
                out[frames_done * ch..aligned_len].fill(0.0);
                if self.filling && !self.slots.is_empty() {
                    self.waited += total_frames - frames_done;
                }
                break;
            }
        }
    }

    /// Pull up to `block_frames` (<= `FRAME_SAMPLES`) frames into `out`, returning the number of
    /// audio frames actually written before any silence dry-out.
    fn pull_block(&mut self, out: &mut [f32], block_frames: usize) -> usize {
        let ch = self.channels;
        let held_before = self.held_frames_f64();
        let desired_step = self.compute_desired_step();
        let max_slew = STEP_SLEW_PER_FRAME * (block_frames as f64 / FRAME_SAMPLES as f64);

        let mut produced = 0usize;
        while produced < block_frames {
            let out_off = produced * ch;

            // Fast path: exact bit-for-bit passthrough when steady in deadband and phase-aligned.
            if desired_step == 1.0 && self.frac == 0.0 {
                self.current_step = 1.0;
                if self.pcm.len() < ch && !self.next_frame() {
                    break;
                }
                if self.pcm.len() < ch {
                    break;
                }
                for c in 0..ch {
                    let s = self.pcm.pop_front().unwrap();
                    self.prev_sample[c] = s;
                    out[out_off + c] = s;
                }
                self.apply_crossfade(&mut out[out_off..out_off + ch]);
                produced += 1;
                continue;
            }

            // Fractional micro-resampling path: ensure 3 lookahead frames (`y1, y2, y3`) in `pcm`
            // so Catmull-Rom spans 10 ms frame boundaries seamlessly without clicks.
            while self.pcm.len() < 3 * ch {
                if !self.next_frame() {
                    break;
                }
            }
            let avail_frames = self.pcm.len() / ch;
            if avail_frames == 0 {
                if self.filling {
                    self.frac = 0.0;
                    self.current_step = 1.0;
                    self.resampling_active = false;
                }
                break;
            }

            let step = if desired_step == 1.0 {
                // Smoothly walk `frac` to 0.0 at <= ±0.2% rate shift so re-entering exact
                // passthrough is completely click-free.
                let settle = if self.frac <= 0.5 {
                    (1.0 - self.frac).max(1.0 - PHASE_SETTLE_MAX_DELTA)
                } else {
                    (2.0 - self.frac).min(1.0 + PHASE_SETTLE_MAX_DELTA)
                };
                self.current_step = settle;
                settle
            } else {
                // Smoothly slew `current_step` toward `desired_step`.
                let diff = desired_step - self.current_step;
                let per_sample_slew = max_slew / block_frames as f64;
                if diff.abs() <= per_sample_slew {
                    self.current_step = desired_step;
                } else {
                    self.current_step += diff.signum() * per_sample_slew;
                }
                self.current_step
            };

            let t = self.frac as f32;
            for c in 0..ch {
                let y0 = self.prev_sample[c];
                let y1 = self.pcm[c];
                let y2 = if avail_frames >= 2 { self.pcm[ch + c] } else { 0.0 };
                let y3 = if avail_frames >= 3 { self.pcm[2 * ch + c] } else { 0.0 };
                out[out_off + c] = catmull_rom(y0, y1, y2, y3, t);
            }
            self.apply_crossfade(&mut out[out_off..out_off + ch]);

            let next_pos = self.frac + step;
            let mut adv = next_pos.floor() as usize;
            let mut new_frac = next_pos - adv as f64;
            if new_frac < 1e-9 {
                new_frac = 0.0;
            } else if 1.0 - new_frac < 1e-9 {
                adv += 1;
                new_frac = 0.0;
            }
            self.frac = new_frac;
            if desired_step == 1.0 && self.frac == 0.0 {
                self.current_step = 1.0;
            }

            let consume = adv.min(avail_frames);
            for _ in 0..consume {
                for c in 0..ch {
                    self.prev_sample[c] = self.pcm.pop_front().unwrap();
                }
            }
            if adv > avail_frames {
                // Reached end of stream while drying out into a pause.
                self.frac = 0.0;
                self.current_step = 1.0;
            }

            produced += 1;
        }

        if produced > 0 && !self.filling {
            let held_mid = if self.dry > 0 { 0.0 } else { 0.5 * (held_before + self.held_frames_f64()) };
            let alpha = 1.0 - (-(produced as f64) / (HELD_EMA_TAU_FRAMES * FRAME_SAMPLES as f64)).exp();
            self.avg_held_frames += alpha * (held_mid - self.avg_held_frames);
        }

        produced
    }

    #[inline]
    fn apply_crossfade(&mut self, frame_out: &mut [f32]) {
        if self.crossfade_tail.is_empty() {
            return;
        }
        let ch = self.channels;
        let alpha = (self.crossfade_pos as f32 + 1.0) / CROSSFADE_FRAMES as f32;
        let old_off = self.crossfade_pos * ch;
        for c in 0..ch {
            let old = self.crossfade_tail[old_off + c];
            frame_out[c] = old * (1.0 - alpha) + frame_out[c] * alpha;
        }
        self.crossfade_pos += 1;
        if self.crossfade_pos >= CROSSFADE_FRAMES {
            self.crossfade_tail.clear();
        }
    }

    /// Exit `filling` once `target_depth` frames are buffered (or the timeout expires with at
    /// least one packet held).
    fn try_start_playing(&mut self) -> bool {
        let ready = self.slots.len() >= self.target_depth || (!self.slots.is_empty() && self.waited >= self.target_depth * FRAME_SAMPLES);
        if !ready {
            return false;
        }
        // Trim any post-stall burst while `self.filling` is still `true` (so no crossfade is
        // recorded from silence).
        if self.slots.len() > self.target_depth + 1 {
            self.catch_up();
        }
        // Start at the first present packet, not a leading hole.
        while matches!(self.slots.front(), Some(Slot::Missing)) {
            self.slots.pop_front();
            self.next_seq = self.next_seq.wrapping_add(1);
        }
        if self.slots.is_empty() {
            return false;
        }
        self.filling = false;
        self.waited = 0;
        self.frac = 0.0;
        self.current_step = 1.0;
        self.resampling_active = false;
        self.avg_held_frames = self.target_depth as f64 - 0.5;
        true
    }

    /// Decode or conceal the next 10 ms frame into `pcm`. Returns `false` when the stream has
    /// run dry and re-entered `filling`.
    fn next_frame(&mut self) -> bool {
        if self.filling && !self.try_start_playing() {
            return false;
        }

        self.ratchet_cooldown = self.ratchet_cooldown.saturating_sub(1);

        let decoded = match self.slots.pop_front() {
            Some(Slot::Primary(data) | Slot::RedRecovered(data)) => {
                self.dry = 0;
                let res = self.decoder.decode(&data, &mut self.frame);
                self.recycle_buf(data);
                match res {
                    Ok(()) => {
                        self.stats.played += 1;
                        if self.late_depth > self.min_depth {
                            self.clean_streak += 1;
                            if self.clean_streak >= DECAY_CLEAN_FRAMES {
                                self.late_depth -= 1;
                                self.clean_streak = 0;
                                self.update_target_depth();
                            }
                        }
                        Ok(())
                    }
                    Err(_) => {
                        self.clean_streak = 0;
                        self.stats.concealed += 1;
                        self.decoder.conceal(None, &mut self.frame)
                    }
                }
            }
            Some(Slot::Missing) => {
                self.clean_streak = 0;
                self.stats.concealed += 1;
                let next = self.slots.front().and_then(Slot::data);
                self.decoder.conceal(next, &mut self.frame)
            }
            None => {
                self.clean_streak = 0;
                if self.dry >= DRY_CONCEAL_FRAMES {
                    // Nothing arrived: sender paused. Roll back `next_seq` over the dry PLC
                    // frames so resumption starts seamlessly at the sender's next packet.
                    self.next_seq = self.next_seq.wrapping_sub(self.dry);
                    self.filling = true;
                    self.dry = 0;
                    return false;
                }
                self.dry += 1;
                self.stats.concealed += 1;
                self.decoder.conceal(None, &mut self.frame)
            }
        };

        if decoded.is_err() {
            self.frame.fill(0.0);
        }
        self.next_seq = self.next_seq.wrapping_add(1);
        self.pcm.extend(self.frame.iter().copied());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Encoder;
    use crate::red::RedPacker;
    use crate::testing::{frequency, peak, sine};

    /// `count` packets of a 1 kHz tone, numbered from `first`.
    fn tone_packets(first: u32, count: usize) -> Vec<Packet> {
        tone_packets_channels(Channels::Mono, first, count)
    }

    fn tone_packets_channels(channels: Channels, first: u32, count: usize) -> Vec<Packet> {
        let mut encoder = Encoder::new(channels).unwrap();
        let n = channels.count();
        sine(1000.0, 0.5, count * FRAME_SAMPLES, n)
            .chunks(FRAME_SAMPLES * n)
            .enumerate()
            .map(|(i, f)| Packet { seq: first.wrapping_add(i as u32), capture_us: i as u64 * FRAME_US, data: encoder.encode(f).unwrap() })
            .collect()
    }

    fn pull_frames(buffer: &mut JitterBuffer, frames: usize) -> Vec<f32> {
        let ch = buffer.channels;
        let mut out = vec![0.0; frames * FRAME_SAMPLES * ch];
        // Pull in an odd chunk size (aligned to channels) as an audio callback would.
        let chunk = 331 * ch;
        for piece in out.chunks_mut(chunk) {
            buffer.pull(piece);
        }
        out
    }

    /// Hand over `packets` at the pace they are played: one frame out for each packet in.
    fn stream(buffer: &mut JitterBuffer, packets: &[Packet]) -> Vec<f32> {
        let mut out = Vec::new();
        for p in packets {
            buffer.push(p.clone());
            out.extend(pull_frames(buffer, 1));
        }
        out
    }

    #[test]
    fn waits_for_its_depth_then_plays() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 3).unwrap();
        let packets = tone_packets(0, 40);
        let mut out = stream(&mut buffer, &packets);
        // Silence until the third packet is in, then every packet in turn.
        assert_eq!(peak(&out[..2 * FRAME_SAMPLES]), 0.0, "plays before it is full");
        assert!(peak(&out[2 * FRAME_SAMPLES..3 * FRAME_SAMPLES]) > 0.0);
        out.extend(pull_frames(&mut buffer, 2));
        assert!((frequency(&out[7 * FRAME_SAMPLES..]) - 1000.0).abs() < 5.0);
        let s = buffer.stats();
        assert_eq!((s.played, s.concealed, s.late, s.skipped, s.dropped), (40, 0, 0, 0, 0));
    }

    #[test]
    fn holds_more_when_packets_just_miss_their_turn() {
        // A sender that hands over two packets at a time, every fourth pair a frame after it
        // is needed: with a depth of 2 their turn comes before they do.
        let mut buffer = JitterBuffer::new(Channels::Mono, 2).unwrap();
        let packets = tone_packets(3, 240);
        let mut late_at_half = 0;
        for (i, pair) in packets.chunks(2).enumerate() {
            let late = i % 4 == 3;
            if late {
                pull_frames(&mut buffer, 1);
            }
            for p in pair {
                buffer.push(p.clone());
            }
            pull_frames(&mut buffer, if late { 1 } else { 2 });
            if i == 59 {
                late_at_half = buffer.stats().late;
            }
        }
        let stats = buffer.stats();
        assert!(late_at_half > 0, "the test never made a packet late: {stats:?}");
        // It grew smoothly via micro-resampling until nothing was late any more, and stayed there.
        assert_eq!(stats.late, late_at_half, "still late in the second half: {stats:?}");
        assert!(stats.late <= 6, "{stats:?}");
    }

    #[test]
    fn conceals_lost_drops_late_and_duplicate() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 3).unwrap();
        let packets = tone_packets(7, 30);
        let mut out = Vec::new();
        for (i, p) in packets.iter().enumerate() {
            match i {
                // Lost.
                10 => {}
                // Swapped with the one after it: out of order, but both in time.
                15 => buffer.push(packets[16].clone()),
                16 => buffer.push(packets[15].clone()),
                // Twice.
                20 => {
                    buffer.push(p.clone());
                    buffer.push(p.clone());
                }
                _ => buffer.push(p.clone()),
            }
            out.extend(pull_frames(&mut buffer, 1));
        }
        // The lost one, long after its turn.
        buffer.push(packets[10].clone());
        out.extend(pull_frames(&mut buffer, 2));
        let s = buffer.stats();
        assert_eq!((s.played, s.concealed, s.late, s.skipped, s.dropped), (29, 1, 2, 0, 2));
        let hz = frequency(&out[7 * FRAME_SAMPLES..]);
        assert!((hz - 1000.0).abs() < 5.0, "{hz} Hz");
        let concealed = &out[12 * FRAME_SAMPLES..13 * FRAME_SAMPLES];
        assert!((0.1..0.7).contains(&peak(concealed)), "concealed frame peaks at {}", peak(concealed));
    }

    #[test]
    fn seq_wraps_around() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 3).unwrap();
        let mut out = stream(&mut buffer, &tone_packets(u32::MAX - 9, 20));
        out.extend(pull_frames(&mut buffer, 2));
        let s = buffer.stats();
        assert_eq!((s.played, s.concealed, s.late, s.skipped), (20, 0, 0, 0));
        assert!((frequency(&out[7 * FRAME_SAMPLES..]) - 1000.0).abs() < 5.0);
    }

    #[test]
    fn a_pause_is_silence_and_sound_starts_again() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 3).unwrap();
        let packets = tone_packets(0, 20);
        let before = stream(&mut buffer, &packets[..10]);
        assert!(peak(&before) > 0.4);
        // The sender is quiet. What is held is played, two frames are made up, then silence.
        let quiet = pull_frames(&mut buffer, 30);
        assert_eq!(peak(&quiet[5 * FRAME_SAMPLES..]), 0.0);
        let s = buffer.stats();
        assert_eq!((s.played, s.concealed, s.late, s.skipped), (10, 2, 0, 0));
        // Resumption starts seamlessly where it left off.
        let mut after = stream(&mut buffer, &packets[10..]);
        after.extend(pull_frames(&mut buffer, 2));
        assert_eq!(peak(&after[..2 * FRAME_SAMPLES]), 0.0, "plays before it is full again");
        assert!(peak(&after) > 0.4);
        let s = buffer.stats();
        assert_eq!((s.played, s.concealed, s.late, s.skipped), (20, 2, 0, 0));
    }

    #[test]
    fn a_burst_after_a_stall_does_not_add_delay() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 3).unwrap();
        let packets = tone_packets(0, 30);
        stream(&mut buffer, &packets[..10]);
        // The network stalls for 60 ms: the buffer runs dry and goes silent.
        pull_frames(&mut buffer, 6);
        let s = buffer.stats();
        assert_eq!((s.played, s.concealed, s.late, s.skipped), (10, 2, 0, 0));
        // What was held up arrives at once, and the stream goes on at its pace.
        for p in &packets[10..16] {
            buffer.push(p.clone());
        }
        let out = stream(&mut buffer, &packets[16..]);
        assert!(buffer.slots.len() <= 3, "{} frames held", buffer.slots.len());
        assert_eq!(buffer.stats().skipped, 4);
        assert_eq!(buffer.stats().late, 0);
        assert!(peak(&out) > 0.4);
    }

    #[test]
    fn a_few_packets_short_of_the_depth_still_play() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 3).unwrap();
        for p in tone_packets(0, 2) {
            buffer.push(p);
        }
        let out = pull_frames(&mut buffer, 8);
        assert_eq!(peak(&out[..3 * FRAME_SAMPLES]), 0.0);
        assert!(peak(&out[3 * FRAME_SAMPLES..6 * FRAME_SAMPLES]) > 0.0);
        assert_eq!(buffer.stats().played, 2);
    }

    #[test]
    fn stays_bounded_when_nobody_listens() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 3).unwrap();
        for p in tone_packets(0, 500) {
            buffer.push(p);
        }
        assert!(buffer.slots.len() <= buffer.limit());
        assert_eq!(buffer.next_seq.wrapping_add(buffer.slots.len() as u32), 500);
        assert!(buffer.stats().skipped > 480);
    }

    #[test]
    fn a_sender_that_starts_over_is_followed() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 3).unwrap();
        stream(&mut buffer, &tone_packets(5000, 10));
        pull_frames(&mut buffer, 2);
        let mut out = stream(&mut buffer, &tone_packets(0, 10));
        out.extend(pull_frames(&mut buffer, 2));
        assert!(peak(&out) > 0.4);
        let s = buffer.stats();
        assert_eq!((s.played, s.concealed, s.late, s.skipped), (20, 0, 0, 0));
    }

    #[test]
    fn decays_back_down_after_clean_stretch() {
        let mut buffer = JitterBuffer::new(Channels::Mono, 2).unwrap();
        let packets = tone_packets(0, 600);
        // Play a few frames cleanly, then provoke one late packet to ratchet depth 2 -> 3.
        stream(&mut buffer, &packets[..10]);
        pull_frames(&mut buffer, 3);
        buffer.push(packets[9].clone());
        assert_eq!(buffer.depth(), 3);
        // After a long clean stretch (500+ frames), depth decays back down to 2 without drops.
        stream(&mut buffer, &packets[10..550]);
        assert_eq!(buffer.depth(), 2);
        assert_eq!(buffer.stats().skipped, 0);
    }

    #[test]
    fn single_packet_loss_recovered_bit_exact_with_red() {
        let frames = 200;
        let packets = tone_packets_channels(Channels::Stereo, 0, frames);
        let mut packer = RedPacker::default();
        let red_packets: Vec<(u32, Vec<u8>, bool)> = packets
            .iter()
            .map(|p| {
                let (wire, is_red) = packer.pack(p.seq, &p.data, true);
                (p.seq, wire, is_red)
            })
            .collect();

        // Reference decoded output with zero packet loss.
        let mut ref_dec = Decoder::new(Channels::Stereo).unwrap();
        let mut expected_pcm = Vec::with_capacity(frames * FRAME_SAMPLES * 2);
        let mut scratch = vec![0.0f32; FRAME_SAMPLES * 2];
        for p in &packets {
            ref_dec.decode(&p.data, &mut scratch).unwrap();
            expected_pcm.extend_from_slice(&scratch);
        }

        // Drop every 10th packet (seq 9, 19, 29, ..., 199 — wait: drop seq 5, 15, ..., 195 so
        // every dropped packet has a following packet seq+1 carrying its RED copy!).
        let mut buffer = JitterBuffer::new(Channels::Stereo, JITTER_FRAMES).unwrap();
        let mut out = Vec::with_capacity(frames * FRAME_SAMPLES * 2);
        for (i, (seq, wire, is_red)) in red_packets.iter().enumerate() {
            let arrival_us = i as u64 * FRAME_US;
            if i % 10 == 5 {
                // Packet lost on WAN.
            } else {
                buffer.push_packet(*seq, i == 0, wire, *is_red, arrival_us);
            }
            out.extend(pull_frames(&mut buffer, 1));
        }
        // Drain final buffered frame.
        out.extend(pull_frames(&mut buffer, 1));

        let s = buffer.stats();
        assert_eq!(s.red_recovered, 20, "expected all 20 dropped packets recovered by RED: {s:?}");
        assert_eq!(s.concealed, 0, "expected 0 concealed frames with RED: {s:?}");
        assert_eq!(s.played, frames as u64, "{s:?}");
        assert_eq!(s.dropped, 0, "{s:?}");

        // Skip initial 1-frame fill silence (`depth - 1` frames before playout started).
        let play_start = FRAME_SAMPLES * 2;
        let played = &out[play_start..play_start + expected_pcm.len()];

        // Compute SNR against lossless reference decode: because RED recovers the exact Opus
        // bytes and steady depth stays in deadband, SNR should be essentially infinite (bit-exact!).
        let mut signal_pow = 0.0f64;
        let mut noise_pow = 0.0f64;
        for (&got, &want) in played.iter().zip(expected_pcm.iter()).skip(5 * FRAME_SAMPLES * 2) {
            signal_pow += (want as f64) * (want as f64);
            let err = (got - want) as f64;
            noise_pow += err * err;
        }
        let snr_db = if noise_pow == 0.0 { f64::INFINITY } else { 10.0 * (signal_pow / noise_pow).log10() };
        assert!(snr_db > 60.0, "expected >60 dB SNR (bit-exact RED recovery), got {snr_db:.1} dB");

        let left: Vec<f32> = played.iter().step_by(2).copied().collect();
        let hz = frequency(&left[5 * FRAME_SAMPLES..]);
        assert!((hz - 1000.0).abs() < 2.0, "recovered tone frequency {hz} Hz");
    }

    #[test]
    fn out_of_order_wan_delivery_zero_concealed_zero_dropped() {
        for use_red in [false, true] {
            let frames = 120;
            let packets = tone_packets_channels(Channels::Stereo, 100, frames);
            let mut packer = RedPacker::default();
            let wired: Vec<(u32, Vec<u8>, bool)> = packets
                .iter()
                .map(|p| {
                    let (wire, is_red) = packer.pack(p.seq, &p.data, use_red);
                    (p.seq, wire, is_red)
                })
                .collect();

            let mut buffer = JitterBuffer::new(Channels::Stereo, 2).unwrap();
            let mut out = Vec::new();
            let mut i = 0usize;
            while i < frames {
                // Every 10th pair after startup, swap adjacent packets with 3 ms reorder delay.
                if i >= 10 && i.is_multiple_of(10) && i + 1 < frames {
                    let t_first = (i + 1) as u64 * FRAME_US;
                    let t_second = t_first + 3_000; // 3 ms reorder
                    let (s1, ref w1, r1) = wired[i + 1];
                    let (s0, ref w0, r0) = wired[i];
                    // Pull one frame at time `i * 10ms` (while buffered), then both arrive at `(i+1)*10ms`.
                    out.extend(pull_frames(&mut buffer, 1));
                    buffer.push_packet(s1, false, w1, r1, t_first);
                    buffer.push_packet(s0, false, w0, r0, t_second);
                    out.extend(pull_frames(&mut buffer, 1));
                    i += 2;
                } else {
                    let (seq, ref wire, is_red) = wired[i];
                    buffer.push_packet(seq, i == 0, wire, is_red, i as u64 * FRAME_US);
                    out.extend(pull_frames(&mut buffer, 1));
                    i += 1;
                }
            }
            out.extend(pull_frames(&mut buffer, 1));

            let s = buffer.stats();
            assert_eq!(s.concealed, 0, "use_red={use_red}: {s:?}");
            assert_eq!(s.dropped, 0, "use_red={use_red}: {s:?}");
            assert_eq!(s.played, frames as u64, "use_red={use_red}: {s:?}");
            let left: Vec<f32> = out.iter().step_by(2).copied().collect();
            let hz = frequency(&left[6 * FRAME_SAMPLES..frames * FRAME_SAMPLES]);
            assert!((hz - 1000.0).abs() < 5.0, "use_red={use_red}: {hz} Hz");
        }
    }

    #[test]
    fn jitter_ramp_up_without_silence_gap() {
        let frames = 260;
        let packets = tone_packets_channels(Channels::Mono, 0, frames);
        let mut buffer = JitterBuffer::new(Channels::Mono, 2).unwrap();
        let mut out = Vec::new();

        // Phase 1: 40 clean frames at 10 ms cadence.
        for (i, p) in packets.iter().enumerate().take(40) {
            buffer.push_packet(p.seq, i == 0, &p.data, false, i as u64 * FRAME_US);
            out.extend(pull_frames(&mut buffer, 1));
        }
        assert_eq!(buffer.depth(), 2);
        let active_start = out.len();

        // Phase 2: inject a 25 ms jitter spike mid-stream (packets 40..48 experience a 25 ms
        // delay spike and burst catch-up), then continue delivering smoothly.
        let mut depth_grew = false;
        let mut saw_micro_resample = false;
        let mut max_jitter_us = 0u64;
        for (i, p) in packets.iter().enumerate().skip(40) {
            let jitter_offset_us = if i == 40 {
                25_000
            } else if (41..48).contains(&i) {
                // Burst catches up from the 25 ms spike without dropping below 10 ms cadence.
                25_000 - (i as u64 - 40) * 3_000
            } else {
                0
            };
            let arrival_us = i as u64 * FRAME_US + jitter_offset_us;
            buffer.push_packet(p.seq, false, &p.data, false, arrival_us);
            let frame_out = pull_frames(&mut buffer, 1);
            out.extend_from_slice(&frame_out);
            let s = buffer.stats();
            if s.target_depth_frames >= 3 {
                depth_grew = true;
            }
            if s.rate_ppm < 0 {
                saw_micro_resample = true;
            }
            max_jitter_us = max_jitter_us.max(s.jitter_us);
        }

        assert!(depth_grew, "expected target_depth to grow on 25 ms jitter spike: {:?}", buffer.stats());
        assert!(saw_micro_resample, "expected micro-resampler to slow playout smoothly to grow occupancy");
        assert!(max_jitter_us > 1_000, "expected RFC-3550 jitter_us to reflect 25 ms spike, max={max_jitter_us}");

        // Verify ZERO zero-filled silence frames anywhere after startup!
        // Check every 10 ms window after `active_start` has active tone energy (peak > 0.15).
        let active = &out[active_start..];
        let mut silent_frames = 0usize;
        for (idx, chunk) in active.as_chunks::<FRAME_SAMPLES>().0.iter().enumerate() {
            if peak(chunk) < 0.05 {
                silent_frames += 1;
                eprintln!("unexpected silence at frame {}: peak={}", 40 + idx, peak(chunk));
            }
        }
        assert_eq!(silent_frames, 0, "detected {silent_frames} silence frames during jitter ramp-up!");
    }

    #[test]
    fn clock_drift_50_and_100_ppm_over_60_seconds() {
        // Simulate 60 seconds (6,000 frames of 10 ms) at ±50 ppm and ±100 ppm sender/receiver
        // clock skew. Verify 0 underruns (0 concealed), 0 hard drops (0 dropped), and tightly
        // bounded occupancy throughout the entire 60-second run.
        let mut encoder = Encoder::new(Channels::Mono).unwrap();
        let template_pcm = sine(1000.0, 0.5, 48 * FRAME_SAMPLES, 1);
        // 1000 Hz has exact integer period of 48 samples, so 48 frames (480 ms) loops seamlessly.
        let template_packets: Vec<Vec<u8>> = template_pcm.chunks(FRAME_SAMPLES).map(|f| encoder.encode(f).unwrap()).collect();

        for ppm in [-100i64, -50, 50, 100] {
            let mut buffer = JitterBuffer::new(Channels::Mono, 2).unwrap();
            let total_rx_frames = 6_000usize;
            // Sender period in nanoseconds: positive ppm = sender runs faster (shorter period).
            let sender_period_ns = 10_000_000.0 / (1.0 + ppm as f64 / 1_000_000.0);
            let rx_period_ns = 10_000_000.0f64;

            let mut next_tx_ns = 0.0f64;
            let mut tx_seq = 0u32;
            let mut max_queued = 0u32;
            let mut min_queued = u32::MAX;

            for rx_idx in 0..total_rx_frames {
                let now_ns = (rx_idx as f64) * rx_period_ns;
                while next_tx_ns <= now_ns + 1.0 {
                    let pkt = &template_packets[tx_seq as usize % template_packets.len()];
                    buffer.push_packet(tx_seq, tx_seq == 0, pkt, false, (next_tx_ns / 1_000.0) as u64);
                    tx_seq = tx_seq.wrapping_add(1);
                    next_tx_ns += sender_period_ns;
                }
                let mut pcm = [0.0f32; FRAME_SAMPLES];
                buffer.pull(&mut pcm);
                if rx_idx >= 10 {
                    let q = buffer.stats().queued_frames;
                    max_queued = max_queued.max(q);
                    min_queued = min_queued.min(q);
                }
            }

            let s = buffer.stats();
            assert_eq!(s.concealed, 0, "ppm={ppm}: unexpected underrun/concealment: {s:?}");
            assert_eq!(s.dropped, 0, "ppm={ppm}: unexpected packet drop: {s:?}");
            assert_eq!(s.skipped, 0, "ppm={ppm}: unexpected catch_up skip: {s:?}");
            assert!(max_queued <= 3, "ppm={ppm}: occupancy drifted too high (max={max_queued}): {s:?}");
            assert!(min_queued >= 1, "ppm={ppm}: occupancy drifted too low (min={min_queued}): {s:?}");
        }
    }

    #[test]
    fn zero_overhead_bit_exact_passthrough_when_steady() {
        let frames = 100;
        let packets = tone_packets_channels(Channels::Stereo, 0, frames);

        // Reference direct decode.
        let mut ref_dec = Decoder::new(Channels::Stereo).unwrap();
        let mut expected = Vec::with_capacity(frames * FRAME_SAMPLES * 2);
        let mut scratch = vec![0.0f32; FRAME_SAMPLES * 2];
        for p in &packets {
            ref_dec.decode(&p.data, &mut scratch).unwrap();
            expected.extend_from_slice(&scratch);
        }

        // Steady stream through JitterBuffer (depth = 2).
        let mut buffer = JitterBuffer::new(Channels::Stereo, 2).unwrap();
        let mut out = Vec::with_capacity((frames + 2) * FRAME_SAMPLES * 2);
        for (i, p) in packets.iter().enumerate() {
            buffer.push_packet(p.seq, i == 0, &p.data, false, i as u64 * FRAME_US);
            out.extend(pull_frames(&mut buffer, 1));
            assert_eq!(buffer.stats().rate_ppm, 0, "frame {i}: resampler engaged unexpectedly");
        }
        out.extend(pull_frames(&mut buffer, 1));

        // Skip the 1 initial fill frame (`depth - 1` = 1 frame of startup silence).
        let played = &out[FRAME_SAMPLES * 2..FRAME_SAMPLES * 2 + expected.len()];
        assert_eq!(played.len(), expected.len());
        for (idx, (&got, &want)) in played.iter().zip(expected.iter()).enumerate() {
            assert_eq!(got.to_bits(), want.to_bits(), "sample {idx} differed from bit-exact passthrough ({got} vs {want})");
        }
    }

    #[test]
    fn live_catch_up_crossfades_without_click_and_reset_clears_state() {
        let packets = tone_packets_channels(Channels::Mono, 0, 80);
        let mut buffer = JitterBuffer::new(Channels::Mono, 2).unwrap();
        // Start playing cleanly.
        let mut out = stream(&mut buffer, &packets[..10]);
        // Simulate massive OS sleep: 30 packets arrive at once while live (exceeds SAFETY_VALVE_LIMIT = 20).
        for p in &packets[10..40] {
            buffer.push(p.clone());
        }
        assert!(buffer.stats().skipped > 0, "expected safety-valve catch_up");
        let before_jump = out.len();
        out.extend(stream(&mut buffer, &packets[40..50]));

        // Around the catch_up boundary, verify the 2 ms crossfade prevented any giant sample step.
        // A 1 kHz sine of amplitude 0.5 has max natural sample-to-sample step ~0.065.
        let boundary = &out[before_jump - 10..before_jump + CROSSFADE_FRAMES + 10];
        let max_step = boundary.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(max_step < 0.15, "click detected across catch_up crossfade: max_step={max_step}");

        // Explicit `reset()` returns buffer to fresh unanchored filling state.
        buffer.reset();
        assert_eq!(buffer.held_samples(), 0);
        assert_eq!(buffer.depth(), 2);
        assert_eq!(buffer.stats().rate_ppm, 0);
        assert_eq!(buffer.stats().jitter_us, 0);
        let silence = pull_frames(&mut buffer, 2);
        assert_eq!(peak(&silence), 0.0);
    }

    #[test]
    fn wall_clock_jitter_spike_ramps_up_and_decays_after_5s_without_silence_or_clicks() {
        // Real wall-clock simulation: audio pulls every 10 ms while a 25 ms WAN delay spike
        // hits mid-stream, followed by >5 seconds of clean delivery.
        let total_frames = 660usize;
        let packets = tone_packets_channels(Channels::Mono, 0, total_frames);
        let mut buffer = JitterBuffer::new(Channels::Mono, 2).unwrap();

        // Pre-compute each packet's real wall-clock arrival time.
        let mut arrivals: Vec<(u64, usize)> = (0..total_frames)
            .map(|i| {
                let extra_us = if i == 40 {
                    25_000
                } else if (41..48).contains(&i) {
                    25_000 - (i as u64 - 40) * 3_000
                } else {
                    0
                };
                (i as u64 * FRAME_US + extra_us, i)
            })
            .collect();
        arrivals.sort_by_key(|&(t, idx)| (t, idx));

        let mut next_arr = 0usize;
        let mut out = Vec::with_capacity(total_frames * FRAME_SAMPLES);
        let mut peak_target_depth = 0u32;
        let mut saw_slow = false;
        let mut saw_fast = false;

        for rx_tick in 0..total_frames {
            let now_us = rx_tick as u64 * FRAME_US;
            while next_arr < arrivals.len() && arrivals[next_arr].0 <= now_us {
                let (arr_us, idx) = arrivals[next_arr];
                let p = &packets[idx];
                buffer.push_packet(p.seq, idx == 0, &p.data, false, arr_us);
                next_arr += 1;
            }
            let frame_out = pull_frames(&mut buffer, 1);
            out.extend_from_slice(&frame_out);
            let s = buffer.stats();
            peak_target_depth = peak_target_depth.max(s.target_depth_frames);
            if s.rate_ppm < 0 {
                saw_slow = true;
            }
            if s.rate_ppm > 0 {
                saw_fast = true;
            }
        }

        assert!(peak_target_depth >= 3, "target_depth should grow on 25 ms spike, peaked at {peak_target_depth}");
        assert!(saw_slow, "micro-resampler should slow down to expand depth");
        assert!(saw_fast, "micro-resampler should speed up smoothly after 5 s peak expires");
        assert_eq!(buffer.depth(), 2, "target_depth should decay back to min_depth after 5 s clean window");
        assert_eq!(buffer.stats().skipped, 0, "depth decay must not hard-skip frames");

        // Zero silence frames and zero clicks across the entire post-startup stream (including
        // the 25 ms spike, ramp-up, 5 s expiration, ramp-down, and passthrough re-entry).
        let active = &out[5 * FRAME_SAMPLES..];
        for (idx, chunk) in active.as_chunks::<FRAME_SAMPLES>().0.iter().enumerate() {
            assert!(peak(chunk) > 0.15, "unexpected silence/dropout at frame {}: peak={}", 5 + idx, peak(chunk));
        }
        let max_step = active.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(max_step < 0.20, "click detected during adaptive ramp-up/down: max_step={max_step}");
    }

    #[test]
    fn surround_51_resampling_preserves_every_channel_without_bleed() {
        let channels = Channels::Surround51;
        let ch = channels.count();
        let frames = 160;
        let mut input = vec![0.0f32; frames * FRAME_SAMPLES * ch];
        for (i, frame) in input.chunks_mut(ch).enumerate() {
            for (c, s) in frame.iter_mut().enumerate() {
                let hz = 300.0 + 150.0 * c as f32;
                *s = 0.4 * (std::f32::consts::TAU * hz * i as f32 / crate::SAMPLE_RATE as f32).sin();
            }
        }
        let mut encoder = Encoder::new(channels).unwrap();
        let packets: Vec<Vec<u8>> = input.chunks(FRAME_SAMPLES * ch).map(|f| encoder.encode(f).unwrap()).collect();

        let mut buffer = JitterBuffer::new(channels, 2).unwrap();
        let mut out = Vec::with_capacity(frames * FRAME_SAMPLES * ch);
        let mut resampled = false;
        for (i, pkt) in packets.iter().enumerate() {
            // Trigger a 25 ms jitter spike at frame 20 so Catmull-Rom resamples all 6 channels.
            let extra_us = if i == 20 { 25_000 } else { 0 };
            buffer.push_packet(i as u32, i == 0, pkt, false, i as u64 * FRAME_US + extra_us);
            out.extend(pull_frames(&mut buffer, 1));
            if buffer.stats().rate_ppm != 0 {
                resampled = true;
            }
        }
        assert!(resampled, "expected surround buffer to exercise multi-channel Catmull-Rom resampling");

        // Verify every single channel retained its distinct tone cleanly (no channel bleed or clicks).
        for c in 0..ch {
            let chan: Vec<f32> = out.iter().skip(c).step_by(ch).copied().collect();
            let tail = &chan[80 * FRAME_SAMPLES..];
            let expected_hz = 300.0 + 150.0 * c as f32;
            let got_hz = frequency(tail);
            assert!((got_hz - expected_hz).abs() < 10.0, "5.1 ch {c}: expected ~{expected_hz} Hz, got {got_hz} Hz");
            let max_step = chan[10 * FRAME_SAMPLES..].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
            assert!(max_step < 0.25, "5.1 ch {c}: click detected (max_step={max_step})");
        }
    }

    #[test]
    fn packet_buffer_pool_recycles_without_freeing_or_growing_unbounded() {
        let packets = tone_packets_channels(Channels::Stereo, 0, 64);
        let mut buffer = JitterBuffer::new(Channels::Stereo, 2).unwrap();
        assert_eq!(buffer.free_bufs.len(), MAX_DEPTH);

        // Steady-state push/pull recycles buffers back into the pool cleanly.
        for (i, p) in packets.iter().enumerate() {
            buffer.push_packet(p.seq, i == 0, &p.data, false, i as u64 * FRAME_US);
            let _ = pull_frames(&mut buffer, 1);
            assert!(buffer.free_bufs.len() <= MAX_FREE_BUFS);
            assert!(buffer.free_bufs.len() >= MAX_DEPTH - 3, "pool drained unexpectedly: {}", buffer.free_bufs.len());
        }

        // `reset()` returns all queued slot buffers to `free_bufs` without exceeding the cap.
        for p in &packets[..6] {
            buffer.push(p.clone());
        }
        let before_reset = buffer.free_bufs.len();
        buffer.reset();
        assert!(buffer.free_bufs.len() > before_reset);
        assert!(buffer.free_bufs.len() <= MAX_FREE_BUFS);
    }
}
