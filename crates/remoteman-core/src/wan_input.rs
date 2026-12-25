//! Shared WAN pointer coalescing and Gaming Mode 2.0 policy for all viewers.
//!
//! Both [`WanPointerCoalescer`] and [`GamingModePolicy`] are pure, platform-independent,
//! zero-unsafe Rust state machines so Linux, Windows, Android, iOS, and macOS viewers share
//! identical latency-tuned input coalescing and gaming configuration logic.

use std::time::{Duration, Instant};

use remoteman_proto::control::{Chroma, Codec, Mode};

/// RTT threshold (5 ms) below which a link is verified as LAN for ignoring transient P50 spikes.
pub const LAN_RECOVERY_THRESHOLD_US: u64 = 5_000;
/// RTT threshold (8 ms) separating low-latency LAN links from WAN / Internet paths.
pub const WAN_RTT_THRESHOLD_US: u64 = 8_000;
/// RTT threshold (20 ms) stepping WAN pointer coalescing from 500 Hz to 250 Hz.
pub const HIGH_WAN_RTT_THRESHOLD_US: u64 = 20_000;

/// Relative pointer coalescing interval on LAN (`< 8 ms` RTT): immediate (0 µs).
pub const LAN_RELATIVE_COALESCE: Duration = Duration::ZERO;
/// Desktop absolute pointer coalescing interval on LAN (`< 8 ms` RTT): immediate (0 µs).
pub const LAN_ABSOLUTE_COALESCE: Duration = Duration::ZERO;
/// Pointer coalescing interval on moderate WAN (`8..20 ms` RTT): 2 ms (500 Hz).
pub const MODERATE_WAN_COALESCE: Duration = Duration::from_micros(2_000);
/// Pointer coalescing interval on higher-latency WAN (`>= 20 ms` RTT): 4 ms (250 Hz).
pub const HIGH_WAN_COALESCE: Duration = Duration::from_micros(4_000);

/// Gaming Mode LAN bitrate ceiling (150 Mbps).
pub const GAMING_LAN_BITRATE_CEILING: u32 = 150_000_000;
/// Gaming Mode WAN bitrate ceiling for up to 1080p60 (25 Mbps).
pub const GAMING_WAN_1080P60_CEILING: u32 = 25_000_000;
/// Gaming Mode WAN bitrate ceiling for up to 1200p60 or 1080p120 (35 Mbps).
pub const GAMING_WAN_1080P120_CEILING: u32 = 35_000_000;
/// Gaming Mode WAN bitrate ceiling for 1440p60+ (50 Mbps).
pub const GAMING_WAN_1440P60_CEILING: u32 = 50_000_000;
/// Gaming Mode WAN bitrate ceiling for 1440p120+ or 4K (65 Mbps).
pub const GAMING_WAN_4K_CEILING: u32 = 65_000_000;

/// Pixel count above which high-DPI Retina / 4K panels downscale to a 1080p short side on WAN.
pub const WAN_DOWNSCALE_MAX_PIXELS: u64 = 2_600_000;
/// Target short side in pixels for WAN Retina / 4K downscaling.
pub const WAN_DOWNSCALE_SHORT_SIDE: u32 = 1_080;

/// Effective path RTT for WAN classification (pointer coalescing, Gaming Mode, and input policy).
///
/// Matches Swift `GamingMode.effectiveRttUs`: on a verified LAN link (`min_us < 5 ms`) whose
/// latest pong is healthy (`< 8 ms`), ignore early connect/keyframe burst spikes lingering in the
/// 64-sample P50 ring. Preserves real WAN P50 and sustained LAN congestion/bufferbloat.
pub fn effective_rtt_us(min_us: u64, p50_us: u64, latest_us: u64) -> u64 {
    if min_us > 0
        && min_us < LAN_RECOVERY_THRESHOLD_US
        && latest_us > 0
        && latest_us < WAN_RTT_THRESHOLD_US
    {
        return latest_us;
    }
    if p50_us > 0 {
        return p50_us;
    }
    if latest_us > 0 {
        return latest_us;
    }
    min_us
}

/// Due relative and desktop-absolute pointer updates returned by [`WanPointerCoalescer::poll_due`].
pub type DuePointerMoves = (Option<(f32, f32)>, Option<(f32, f32)>);

/// RTT-adaptive mouse coalescer for both relative (FPS/raw) and absolute (desktop) motion.
///
/// - Accumulates relative deltas in `f64` to eliminate sub-pixel rounding drift across high-rate
///   mouse reports (1000–8000 Hz gaming mice).
/// - Coalesces absolute moves to the newest coordinate while deduplicating exact repeats.
/// - Exposes [`Self::flush_relative`] and [`Self::flush_absolute`] for 0 µs immediate flushing
///   ahead of any mouse button or keyboard edge so shooting/clicking incurs zero added latency.
/// - Exposes [`Self::next_deadline`] and [`Self::poll_due`] so event loops flush trailing motion
///   promptly once the hand stops moving.
#[derive(Debug, Clone, Default)]
pub struct WanPointerCoalescer {
    rtt_us: u64,
    rel_dx: f64,
    rel_dy: f64,
    rel_pending: bool,
    rel_last_sent: Option<Instant>,
    abs_pending: Option<(f32, f32)>,
    abs_last_sent: Option<Instant>,
    abs_last_emitted: Option<(f32, f32)>,
}

impl WanPointerCoalescer {
    /// Create a coalescer starting in LAN mode (`rtt_us = 0`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a coalescer initialized with an RTT estimate in microseconds.
    pub fn with_rtt_us(rtt_us: u64) -> Self {
        Self { rtt_us, ..Self::default() }
    }

    /// Update the measured path RTT in microseconds.
    pub fn set_rtt_us(&mut self, rtt_us: u64) {
        self.rtt_us = rtt_us;
    }

    /// Current path RTT estimate in microseconds.
    pub fn rtt_us(&self) -> u64 {
        self.rtt_us
    }

    /// Current coalescing interval for relative pointer moves.
    pub fn relative_interval(&self) -> Duration {
        if self.rtt_us >= HIGH_WAN_RTT_THRESHOLD_US {
            HIGH_WAN_COALESCE
        } else if self.rtt_us >= WAN_RTT_THRESHOLD_US {
            MODERATE_WAN_COALESCE
        } else {
            LAN_RELATIVE_COALESCE
        }
    }

    /// Current coalescing interval for desktop absolute pointer moves.
    pub fn absolute_interval(&self) -> Duration {
        if self.rtt_us >= HIGH_WAN_RTT_THRESHOLD_US {
            HIGH_WAN_COALESCE
        } else if self.rtt_us >= WAN_RTT_THRESHOLD_US {
            MODERATE_WAN_COALESCE
        } else {
            LAN_ABSOLUTE_COALESCE
        }
    }

    /// Clear any pending motion and deduplication history while keeping the RTT setting.
    pub fn reset(&mut self) {
        self.rel_dx = 0.0;
        self.rel_dy = 0.0;
        self.rel_pending = false;
        self.rel_last_sent = None;
        self.abs_pending = None;
        self.abs_last_sent = None;
        self.abs_last_emitted = None;
    }

    /// Whether either relative or absolute pointer motion is buffered and awaiting flush.
    pub fn has_pending(&self) -> bool {
        self.rel_pending || self.abs_pending.is_some()
    }

    /// Push one relative pointer delta `(dx, dy)` at `now`.
    ///
    /// Accumulates in `f64` for zero sub-pixel drift and emits immediately when the coalescing
    /// interval has elapsed (or is zero, or this is the first move).
    pub fn push_relative(&mut self, dx: f32, dy: f32, now: Instant) -> Option<(f32, f32)> {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return None;
        }
        self.rel_dx += dx as f64;
        self.rel_dy += dy as f64;
        if self.rel_dx == 0.0 && self.rel_dy == 0.0 {
            self.rel_pending = false;
            return None;
        }
        self.rel_pending = true;

        if self.relative_is_due(now) {
            self.emit_relative(now)
        } else {
            None
        }
    }

    /// Push one desktop absolute pointer position `(x, y)` at `now`.
    ///
    /// Keeps only the newest position within the coalescing window, deduplicates exact repeats
    /// of the last emitted coordinate, and emits immediately when the interval has elapsed or is 0.
    pub fn push_absolute(&mut self, x: f32, y: f32, now: Instant) -> Option<(f32, f32)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if let Some((lx, ly)) = self.abs_last_emitted
            && x == lx
            && y == ly
        {
            self.abs_pending = None;
            return None;
        }
        self.abs_pending = Some((x, y));

        if self.absolute_is_due(now) {
            self.emit_absolute(now)
        } else {
            None
        }
    }

    /// Immediately flush any buffered relative motion (0 µs wait).
    ///
    /// Call before sending any mouse button or keyboard edge so click/shoot actions never sit
    /// behind coalesced aim updates.
    pub fn flush_relative(&mut self, now: Instant) -> Option<(f32, f32)> {
        self.emit_relative(now)
    }

    /// Immediately flush any buffered desktop absolute position (0 µs wait).
    ///
    /// Call before sending any `Button`, `ButtonAt`, or `Key` edge so pointer coordinates are
    /// synchronized with zero delay.
    pub fn flush_absolute(&mut self, now: Instant) -> Option<(f32, f32)> {
        self.emit_absolute(now)
    }

    /// Emit any buffered relative and/or absolute motion whose coalescing interval has elapsed.
    pub fn poll_due(&mut self, now: Instant) -> DuePointerMoves {
        let rel = if self.rel_pending && self.relative_is_due(now) {
            self.emit_relative(now)
        } else {
            None
        };
        let abs = if self.abs_pending.is_some() && self.absolute_is_due(now) {
            self.emit_absolute(now)
        } else {
            None
        };
        (rel, abs)
    }

    /// Earliest instant at which buffered pointer motion becomes due for [`Self::poll_due`].
    pub fn next_deadline(&self) -> Option<Instant> {
        let rel_due = self
            .rel_pending
            .then(|| self.rel_last_sent.map(|t| t + self.relative_interval()))
            .flatten();
        let abs_due = self
            .abs_pending
            .is_some()
            .then(|| self.abs_last_sent.map(|t| t + self.absolute_interval()))
            .flatten();
        match (rel_due, abs_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    fn relative_is_due(&self, now: Instant) -> bool {
        let interval = self.relative_interval();
        interval.is_zero()
            || self
                .rel_last_sent
                .is_none_or(|last| now.saturating_duration_since(last) >= interval)
    }

    fn absolute_is_due(&self, now: Instant) -> bool {
        let interval = self.absolute_interval();
        interval.is_zero()
            || self
                .abs_last_sent
                .is_none_or(|last| now.saturating_duration_since(last) >= interval)
    }

    fn emit_relative(&mut self, now: Instant) -> Option<(f32, f32)> {
        if !self.rel_pending {
            return None;
        }
        let dx = self.rel_dx as f32;
        let dy = self.rel_dy as f32;
        self.rel_dx = 0.0;
        self.rel_dy = 0.0;
        self.rel_pending = false;
        if dx == 0.0 && dy == 0.0 {
            return None;
        }
        self.rel_last_sent = Some(now);
        Some((dx, dy))
    }

    fn emit_absolute(&mut self, now: Instant) -> Option<(f32, f32)> {
        let (x, y) = self.abs_pending.take()?;
        self.abs_last_sent = Some(now);
        self.abs_last_emitted = Some((x, y));
        Some((x, y))
    }
}

/// Inputs describing the viewer's display, link RTT, bitrate cap, and decoder capabilities for
/// [`GamingModePolicy::compute_gaming_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamingPlanInput {
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    pub rtt_us: u64,
    pub current_bitrate_limit: u32,
    pub available_decoders: Vec<Mode>,
    pub hdr_active: bool,
    pub prefer_8bit_sdr: bool,
}

/// Platform-independent Gaming Mode 2.0 target configuration computed by
/// [`GamingModePolicy::compute_gaming_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamingPlan {
    pub bitrate_limit: u32,
    pub decoders: Vec<Mode>,
    pub downscale_size: Option<(u32, u32)>,
    pub gaming_hint: bool,
}

/// Universal Gaming Mode 2.0 policy shared across all viewers.
pub struct GamingModePolicy;

impl GamingModePolicy {
    /// Returns `true` when the link RTT indicates a WAN / Internet path (`>= 8 ms`).
    pub fn is_wan(rtt_us: u64) -> bool {
        rtt_us >= WAN_RTT_THRESHOLD_US
    }

    /// Compute an even-dimension, aspect-preserving 1080p-short-side target size for high-DPI
    /// Retina or 4K panels on WAN (`rtt_us >= 8 ms`, pixels `> 2.6 MP`, short side `> 1080`).
    ///
    /// Returns `None` on LAN or when the display is already at or below the threshold.
    pub fn wan_downscale_size(width: u32, height: u32, rtt_us: u64) -> Option<(u32, u32)> {
        if !Self::is_wan(rtt_us) || width == 0 || height == 0 {
            return None;
        }
        let pixels = (width as u64) * (height as u64);
        let short_side = width.min(height);
        if pixels <= WAN_DOWNSCALE_MAX_PIXELS || short_side <= WAN_DOWNSCALE_SHORT_SIDE {
            return None;
        }
        let factor = (WAN_DOWNSCALE_SHORT_SIDE as f64) / (short_side as f64);
        let scale_even = |v: u32| -> u32 {
            let half = ((v as f64) * factor / 2.0).round();
            ((half as u32).saturating_mul(2)).max(2)
        };
        let new_w = if width <= height { WAN_DOWNSCALE_SHORT_SIDE } else { scale_even(width) };
        let new_h = if height <= width { WAN_DOWNSCALE_SHORT_SIDE } else { scale_even(height) };
        Some((new_w, new_h))
    }

    /// Resolution- and refresh-aware Gaming Mode bitrate ceiling in bits/s before user-cap clamping.
    ///
    /// - LAN (`rtt_us < 8 ms`): 150 Mbps.
    /// - WAN (`rtt_us >= 8 ms`):
    ///   - `<= 1080p60`: 25 Mbps
    ///   - `<= 1200p60` or `<= 1080p120`: 35 Mbps
    ///   - `1440p60+`: 50 Mbps
    ///   - `1440p120+` or `4K`: 65 Mbps
    pub fn target_bitrate_ceiling(width: u32, height: u32, refresh: u32, rtt_us: u64) -> u32 {
        if !Self::is_wan(rtt_us) {
            return GAMING_LAN_BITRATE_CEILING;
        }
        if width == 0 || height == 0 {
            return GAMING_WAN_1080P60_CEILING;
        }
        let pixels = (width as u64) * (height as u64);
        let hz = refresh.max(1);
        if pixels <= 1_920 * 1_080 && hz <= 60 {
            return GAMING_WAN_1080P60_CEILING;
        }
        if (pixels <= 1_920 * 1_200 && hz <= 60) || (pixels <= 1_920 * 1_080 && hz <= 120) {
            return GAMING_WAN_1080P120_CEILING;
        }
        if (pixels >= 2_560 * 1_440 && hz >= 120) || pixels >= 3_840 * 1_600 {
            return GAMING_WAN_4K_CEILING;
        }
        GAMING_WAN_1440P60_CEILING
    }

    /// Effective Gaming Mode wire bitrate in bits/s for an explicit user cap (`0` = automatic).
    ///
    /// - WAN (`rtt_us >= 8 ms`): clamps explicit caps down to `ceiling` (never raising a lower
    ///   user cap) and uses `ceiling` when automatic (`0`).
    /// - LAN (`rtt_us < 8 ms`): preserves any explicit user choice (including `200`/`300`/`500 Mb/s`
    ///   overrides), falling back to the `150 Mb/s` default ceiling when automatic (`0`).
    pub fn effective_bitrate_limit(
        user_bitrate_limit: u32,
        width: u32,
        height: u32,
        refresh: u32,
        rtt_us: u64,
    ) -> u32 {
        let ceiling = Self::target_bitrate_ceiling(width, height, refresh, rtt_us);
        if user_bitrate_limit == 0 {
            return ceiling;
        }
        if Self::is_wan(rtt_us) {
            user_bitrate_limit.min(ceiling)
        } else {
            user_bitrate_limit
        }
    }

    /// Filter and order hardware decoders for Gaming Mode:
    /// - Removes `Chroma::C444`.
    /// - Places `Codec::Av1` 4:2:0 ahead of `Codec::Hevc` 4:2:0.
    /// - When `prefer_8bit_sdr && !hdr_active`, prefers `depth: 8` ahead of `depth: 10` (per
    ///   protocol rules, a 10-bit decoder decodes 8-bit of the same codec/chroma), keeping
    ///   `depth: 10` in the offer list as fallback for 10-bit-only hosts.
    pub fn prioritize_decoders(
        available_decoders: &[Mode],
        hdr_active: bool,
        prefer_8bit_sdr: bool,
    ) -> Vec<Mode> {
        let want_8bit = prefer_8bit_sdr && !hdr_active;
        let mut out = Vec::with_capacity(available_decoders.len() * 2);

        let mut push_unique = |mode: Mode| {
            if !out.contains(&mode) {
                out.push(mode);
            }
        };

        for codec in [Codec::Av1, Codec::Hevc] {
            let codec_modes: Vec<Mode> = available_decoders
                .iter()
                .copied()
                .filter(|m| m.chroma == Chroma::C420 && m.codec == codec)
                .collect();
            if codec_modes.is_empty() {
                continue;
            }

            let has_8 = codec_modes.iter().any(|m| m.depth == 8);
            let has_10_or_higher = codec_modes.iter().any(|m| m.depth >= 10);

            if want_8bit {
                if has_8 || has_10_or_higher {
                    push_unique(Mode { codec, chroma: Chroma::C420, depth: 8 });
                }
                for &m in &codec_modes {
                    if m.depth == 10 {
                        push_unique(m);
                    }
                }
                for &m in &codec_modes {
                    if m.depth != 8 && m.depth != 10 {
                        push_unique(m);
                    }
                }
            } else {
                for &m in &codec_modes {
                    if m.depth == 10 {
                        push_unique(m);
                    }
                }
                for &m in &codec_modes {
                    if m.depth == 8 {
                        push_unique(m);
                    }
                }
                for &m in &codec_modes {
                    if m.depth != 8 && m.depth != 10 {
                        push_unique(m);
                    }
                }
            }
        }

        out
    }

    /// Compute the complete Gaming Mode 2.0 configuration plan.
    pub fn compute_gaming_plan(input: &GamingPlanInput) -> GamingPlan {
        let downscale_size = Self::wan_downscale_size(input.width, input.height, input.rtt_us);
        let (eff_w, eff_h) = downscale_size.unwrap_or((input.width, input.height));
        let bitrate_limit = Self::effective_bitrate_limit(
            input.current_bitrate_limit,
            eff_w,
            eff_h,
            input.refresh,
            input.rtt_us,
        );
        let decoders = Self::prioritize_decoders(
            &input.available_decoders,
            input.hdr_active,
            input.prefer_8bit_sdr,
        );
        GamingPlan {
            bitrate_limit,
            decoders,
            downscale_size,
            gaming_hint: true,
        }
    }
}

/// Free-function convenience alias for [`GamingModePolicy::compute_gaming_plan`].
pub fn compute_gaming_plan(input: &GamingPlanInput) -> GamingPlan {
    GamingModePolicy::compute_gaming_plan(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalescer_intervals_across_lan_moderate_wan_and_high_wan() {
        let mut c = WanPointerCoalescer::new();
        assert_eq!(c.relative_interval(), Duration::ZERO);
        assert_eq!(c.absolute_interval(), Duration::ZERO);

        c.set_rtt_us(7_999);
        assert_eq!(c.relative_interval(), Duration::ZERO);
        assert_eq!(c.absolute_interval(), Duration::ZERO);

        // 12 ms moderate WAN -> 2 ms (500 Hz) for both relative and desktop.
        c.set_rtt_us(8_000);
        assert_eq!(c.relative_interval(), Duration::from_micros(2_000));
        assert_eq!(c.absolute_interval(), Duration::from_micros(2_000));
        c.set_rtt_us(12_000);
        assert_eq!(c.relative_interval(), Duration::from_micros(2_000));
        assert_eq!(c.absolute_interval(), Duration::from_micros(2_000));
        c.set_rtt_us(19_999);
        assert_eq!(c.relative_interval(), Duration::from_micros(2_000));
        assert_eq!(c.absolute_interval(), Duration::from_micros(2_000));

        // 32 ms higher WAN -> 4 ms (250 Hz) for both relative and desktop.
        c.set_rtt_us(20_000);
        assert_eq!(c.relative_interval(), Duration::from_micros(4_000));
        assert_eq!(c.absolute_interval(), Duration::from_micros(4_000));
        c.set_rtt_us(32_000);
        assert_eq!(c.relative_interval(), Duration::from_micros(4_000));
        assert_eq!(c.absolute_interval(), Duration::from_micros(4_000));
    }

    #[test]
    fn lan_vs_wan_coalescing_timing_and_dedup() {
        let t0 = Instant::now();

        // LAN: both relative and absolute are immediate (0 us) with zero buffering delay.
        let mut lan = WanPointerCoalescer::with_rtt_us(2_000);
        assert_eq!(lan.push_relative(1.0, 2.0, t0), Some((1.0, 2.0)));
        assert_eq!(lan.push_relative(3.0, -1.0, t0 + Duration::from_micros(50)), Some((3.0, -1.0)));
        assert_eq!(lan.push_relative(2.0, 4.0, t0 + Duration::from_micros(100)), Some((2.0, 4.0)));
        assert_eq!(lan.next_deadline(), None);

        // LAN desktop absolute emits immediately on every distinct move, dedupes exact repeats.
        assert_eq!(lan.push_absolute(0.25, 0.50, t0), Some((0.25, 0.50)));
        assert_eq!(lan.push_absolute(0.25, 0.50, t0 + Duration::from_micros(10)), None);
        assert_eq!(lan.push_absolute(0.26, 0.50, t0 + Duration::from_micros(10)), Some((0.26, 0.50)));

        // Moderate WAN (12 ms RTT -> 2 ms window).
        let mut wan12 = WanPointerCoalescer::with_rtt_us(12_000);
        assert_eq!(wan12.push_absolute(0.1, 0.1, t0), Some((0.1, 0.1)));
        assert_eq!(wan12.push_absolute(0.2, 0.1, t0 + Duration::from_micros(500)), None);
        assert_eq!(wan12.push_absolute(0.3, 0.1, t0 + Duration::from_micros(1_500)), None);
        assert_eq!(wan12.next_deadline(), Some(t0 + Duration::from_micros(2_000)));
        assert_eq!(wan12.poll_due(t0 + Duration::from_micros(1_999)), (None, None));
        assert_eq!(
            wan12.poll_due(t0 + Duration::from_micros(2_000)),
            (None, Some((0.3, 0.1)))
        );
        assert_eq!(wan12.next_deadline(), None);

        // Higher WAN (32 ms RTT -> 4 ms window).
        let mut wan32 = WanPointerCoalescer::with_rtt_us(32_000);
        assert_eq!(wan32.push_relative(2.0, 0.0, t0), Some((2.0, 0.0)));
        assert_eq!(wan32.push_relative(1.0, 1.0, t0 + Duration::from_micros(1_000)), None);
        assert_eq!(wan32.push_relative(2.0, 3.0, t0 + Duration::from_micros(3_000)), None);
        assert_eq!(wan32.next_deadline(), Some(t0 + Duration::from_micros(4_000)));
        assert_eq!(wan32.poll_due(t0 + Duration::from_micros(3_999)), (None, None));
        assert_eq!(
            wan32.poll_due(t0 + Duration::from_micros(4_000)),
            (Some((3.0, 4.0)), None)
        );
        assert_eq!(wan32.next_deadline(), None);
    }

    #[test]
    fn exact_f64_accumulation_zero_drift_over_1000_subpixel_moves() {
        let t0 = Instant::now();
        let mut c = WanPointerCoalescer::with_rtt_us(32_000); // 4 ms window

        // First move seeds the send timestamp.
        assert_eq!(c.push_relative(100.0, -50.0, t0), Some((100.0, -50.0)));

        // Feed 1,000 tiny sub-pixel increments inside the 4 ms window on top of an initial
        // large step inside the same batch — naive f32 accumulation loses huge precision here.
        let big = 100.0_f32;
        let step_x = 0.0001_f32;
        let step_y = -0.0003_f32;
        assert_eq!(c.push_relative(big, -big, t0 + Duration::from_micros(10)), None);

        let mut expected_x = big as f64;
        let mut expected_y = (-big) as f64;
        let mut naive_f32_x = big;
        for i in 0..1_000u64 {
            let ts = t0 + Duration::from_micros(20 + i * 2);
            assert_eq!(c.push_relative(step_x, step_y, ts), None);
            expected_x += step_x as f64;
            expected_y += step_y as f64;
            naive_f32_x += step_x;
        }

        let (emitted_x, emitted_y) = c.poll_due(t0 + Duration::from_micros(4_000)).0.unwrap();
        assert_eq!(emitted_x, expected_x as f32);
        assert_eq!(emitted_y, expected_y as f32);
        // Confirm naive f32 actually drifted on this exact sequence while f64 stayed exact.
        assert_ne!(naive_f32_x, expected_x as f32);
        assert!((emitted_x - 100.1_f32).abs() < 1e-5);
        assert!((emitted_y - (-100.3_f32)).abs() < 1e-5);
    }

    #[test]
    fn zero_us_flush_before_click_and_key_edges() {
        let t0 = Instant::now();
        let mut c = WanPointerCoalescer::with_rtt_us(35_000); // 4 ms WAN window

        // Seed both paths.
        assert_eq!(c.push_relative(5.0, 0.0, t0), Some((5.0, 0.0)));
        assert_eq!(c.push_absolute(0.2, 0.2, t0), Some((0.2, 0.2)));

        // Buffer moves just 100 us later (far inside the 4 ms window).
        let t1 = t0 + Duration::from_micros(100);
        assert_eq!(c.push_relative(12.5, -3.5, t1), None);
        assert_eq!(c.push_absolute(0.6, 0.4, t1), None);
        assert!(c.has_pending());

        // Mouse click / key edge arrives 1 us later -> 0 us immediate flush!
        let t_click = t1 + Duration::from_micros(1);
        assert_eq!(c.flush_relative(t_click), Some((12.5, -3.5)));
        assert_eq!(c.flush_absolute(t_click), Some((0.6, 0.4)));
        assert!(!c.has_pending());
        assert_eq!(c.next_deadline(), None);

        // Subsequent flush with nothing pending returns None.
        assert_eq!(c.flush_relative(t_click), None);
        assert_eq!(c.flush_absolute(t_click), None);
    }

    #[test]
    fn trailing_poll_due_flushes_when_hand_stops_and_handles_dynamic_rtt_drop() {
        let t0 = Instant::now();
        let mut c = WanPointerCoalescer::with_rtt_us(32_000);

        assert_eq!(c.push_relative(1.0, 0.0, t0), Some((1.0, 0.0)));
        assert_eq!(c.push_absolute(0.1, 0.1, t0), Some((0.1, 0.1)));

        // Hand moves briefly then stops at t0 + 500 us.
        let t1 = t0 + Duration::from_micros(500);
        assert_eq!(c.push_relative(0.5, 0.5, t1), None);
        assert_eq!(c.push_absolute(0.25, 0.75, t1), None);

        let deadline = c.next_deadline().expect("trailing move must have deadline");
        assert_eq!(deadline, t0 + Duration::from_micros(4_000));
        assert_eq!(c.poll_due(t0 + Duration::from_micros(3_000)), (None, None));
        assert_eq!(c.poll_due(deadline), (Some((0.5, 0.5)), Some((0.25, 0.75))));
        assert_eq!(c.next_deadline(), None);

        // Dynamic RTT drop from 32 ms WAN to 2 ms LAN while pending flushes immediately on poll.
        let t2 = deadline + Duration::from_micros(600);
        assert_eq!(c.push_relative(2.0, 0.0, t2), None);
        assert_eq!(c.push_absolute(0.5, 0.5, t2), None);
        c.set_rtt_us(2_000);
        assert_eq!(c.poll_due(t2), (Some((2.0, 0.0)), Some((0.5, 0.5))));
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn ignores_non_finite_zero_and_cancelling_moves() {
        let t0 = Instant::now();
        let mut c = WanPointerCoalescer::with_rtt_us(25_000);
        assert_eq!(c.push_relative(0.0, 0.0, t0), None);
        assert_eq!(c.push_relative(f32::NAN, 1.0, t0), None);
        assert_eq!(c.push_relative(1.0, f32::INFINITY, t0), None);
        assert_eq!(c.push_absolute(f32::NAN, 0.5, t0), None);
        assert_eq!(c.push_absolute(0.5, f32::NEG_INFINITY, t0), None);

        // Exact cancellation in the same window leaves nothing pending.
        assert_eq!(c.push_relative(1.0, 0.0, t0), Some((1.0, 0.0)));
        assert_eq!(c.push_relative(2.0, -3.0, t0 + Duration::from_micros(100)), None);
        assert_eq!(c.push_relative(-2.0, 3.0, t0 + Duration::from_micros(200)), None);
        assert!(!c.has_pending());
        assert_eq!(c.next_deadline(), None);

        // Returning absolute pointer to last-emitted coordinate cancels pending move.
        assert_eq!(c.push_absolute(0.5, 0.5, t0), Some((0.5, 0.5)));
        assert_eq!(c.push_absolute(0.6, 0.5, t0 + Duration::from_micros(100)), None);
        assert!(c.has_pending());
        assert_eq!(c.push_absolute(0.5, 0.5, t0 + Duration::from_micros(200)), None);
        assert!(!c.has_pending());
    }

    fn all_10bit_decoders() -> Vec<Mode> {
        vec![
            Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
            Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
            Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
        ]
    }

    #[test]
    fn gaming_plan_bitrate_ceilings_across_resolutions_and_cap_clamping() {
        // Direct ceiling verification across all LAN and WAN tiers.
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(1920, 1080, 60, 2_000), 150_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(3840, 2160, 120, 7_999), 150_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(1920, 1080, 60, 8_000), 25_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(1662, 1080, 60, 35_000), 25_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(1920, 1200, 60, 35_000), 35_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(1920, 1080, 120, 35_000), 35_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(2560, 1440, 60, 35_000), 50_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(2560, 1440, 90, 35_000), 50_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(2560, 1440, 120, 35_000), 65_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(3840, 2160, 60, 35_000), 65_000_000);
        assert_eq!(GamingModePolicy::target_bitrate_ceiling(3840, 2160, 120, 35_000), 65_000_000);

        // Cap clamping: NEVER raises a 20 Mbps user cap on LAN or WAN!
        let lan_low_cap = compute_gaming_plan(&GamingPlanInput {
            width: 2560,
            height: 1440,
            refresh: 120,
            rtt_us: 2_000,
            current_bitrate_limit: 20_000_000,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(lan_low_cap.bitrate_limit, 20_000_000);
        assert_eq!(lan_low_cap.downscale_size, None);
        assert!(lan_low_cap.gaming_hint);

        // Explicit LAN overrides above 150 Mbps are preserved (not clamped down).
        let lan_300 = compute_gaming_plan(&GamingPlanInput {
            width: 2560,
            height: 1440,
            refresh: 120,
            rtt_us: 2_000,
            current_bitrate_limit: 300_000_000,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(lan_300.bitrate_limit, 300_000_000);
        let lan_500 = compute_gaming_plan(&GamingPlanInput {
            width: 2560,
            height: 1440,
            refresh: 120,
            rtt_us: 2_000,
            current_bitrate_limit: 500_000_000,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(lan_500.bitrate_limit, 500_000_000);
        assert_eq!(GamingModePolicy::effective_bitrate_limit(0, 2560, 1440, 120, 2_000), 150_000_000);
        assert_eq!(GamingModePolicy::effective_bitrate_limit(300_000_000, 1920, 1080, 60, 30_000), 25_000_000);

        let wan_low_cap = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 60,
            rtt_us: 30_000,
            current_bitrate_limit: 20_000_000,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(wan_low_cap.bitrate_limit, 20_000_000);

        // High cap (100 Mbps) gets clamped down to WAN 1080p60 ceiling (25 Mbps).
        let wan_high_cap = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 60,
            rtt_us: 30_000,
            current_bitrate_limit: 100_000_000,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(wan_high_cap.bitrate_limit, 25_000_000);

        // Unlimited (0) uses the full ceiling (e.g., 1080p120 -> 35 Mbps, ultrawide 2560x1080@60 -> 50 Mbps).
        let wan_1080p120 = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 120,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(wan_1080p120.bitrate_limit, 35_000_000);
        assert_eq!(wan_1080p120.downscale_size, None);

        let wan_uw1080 = compute_gaming_plan(&GamingPlanInput {
            width: 2560,
            height: 1080,
            refresh: 60,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(wan_uw1080.downscale_size, None);
        assert_eq!(wan_uw1080.bitrate_limit, 50_000_000);
    }

    #[test]
    fn gaming_plan_wan_retina_4k_and_1440p_downscale() {
        // 13" MacBook Air Retina 2560x1664@60 on WAN -> 1662x1080, 25 Mbps.
        let retina13 = compute_gaming_plan(&GamingPlanInput {
            width: 2560,
            height: 1664,
            refresh: 60,
            rtt_us: 40_000,
            current_bitrate_limit: 0,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(retina13.downscale_size, Some((1662, 1080)));
        assert_eq!(retina13.bitrate_limit, 25_000_000);

        // 15" MacBook Air Retina 2880x1864@60 on WAN -> 1668x1080, 25 Mbps.
        let retina15 = compute_gaming_plan(&GamingPlanInput {
            width: 2880,
            height: 1864,
            refresh: 60,
            rtt_us: 40_000,
            current_bitrate_limit: 0,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(retina15.downscale_size, Some((1668, 1080)));
        assert_eq!(retina15.bitrate_limit, 25_000_000);

        // 4K 3840x2160@60 on WAN -> 1920x1080, 25 Mbps; @120 -> 1920x1080, 35 Mbps.
        let uhd60 = compute_gaming_plan(&GamingPlanInput {
            width: 3840,
            height: 2160,
            refresh: 60,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(uhd60.downscale_size, Some((1920, 1080)));
        assert_eq!(uhd60.bitrate_limit, 25_000_000);

        let uhd120 = compute_gaming_plan(&GamingPlanInput {
            width: 3840,
            height: 2160,
            refresh: 120,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(uhd120.downscale_size, Some((1920, 1080)));
        assert_eq!(uhd120.bitrate_limit, 35_000_000);

        // 1440p 2560x1440@60 on WAN -> 1920x1080, 25 Mbps; on LAN -> no downscale, 80 Mbps.
        let qhd_wan = compute_gaming_plan(&GamingPlanInput {
            width: 2560,
            height: 1440,
            refresh: 60,
            rtt_us: 20_000,
            current_bitrate_limit: 0,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(qhd_wan.downscale_size, Some((1920, 1080)));
        assert_eq!(qhd_wan.bitrate_limit, 25_000_000);

        let qhd_lan = compute_gaming_plan(&GamingPlanInput {
            width: 2560,
            height: 1440,
            refresh: 120,
            rtt_us: 3_000,
            current_bitrate_limit: 0,
            available_decoders: all_10bit_decoders(),
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(qhd_lan.downscale_size, None);
        assert_eq!(qhd_lan.bitrate_limit, 150_000_000);

        // 1920x1200 (<= 2.6 MP) does NOT downscale on WAN.
        assert_eq!(GamingModePolicy::wan_downscale_size(1920, 1200, 35_000), None);
        // Portrait Retina display 1664x2560 -> 1080x1662.
        assert_eq!(GamingModePolicy::wan_downscale_size(1664, 2560, 35_000), Some((1080, 1662)));
    }

    #[test]
    fn gaming_plan_decoders_av1_first_and_8bit_sdr_with_10bit_fallback() {
        let av1_8 = Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 };
        let av1_10 = Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 };
        let hevc_8 = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };
        let hevc_10 = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 };
        let hevc_444 = Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 };

        // Standard 10-bit input without prefer_8bit_sdr -> strips 4:4:4, AV1 first, then HEVC.
        let p_10 = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 60,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: vec![hevc_444, hevc_10, av1_10],
            hdr_active: false,
            prefer_8bit_sdr: false,
        });
        assert_eq!(p_10.decoders, vec![av1_10, hevc_10]);

        // prefer_8bit_sdr on SDR -> 8-bit ahead of 10-bit per codec, 10-bit kept as fallback.
        let p_sdr8 = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 60,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: vec![hevc_444, hevc_10, av1_10, av1_8, hevc_8],
            hdr_active: false,
            prefer_8bit_sdr: true,
        });
        assert_eq!(p_sdr8.decoders, vec![av1_8, av1_10, hevc_8, hevc_10]);

        // Even when caller only lists 10-bit decoders, prefer_8bit_sdr offers 8-bit first with
        // 10-bit fallback (since 10-bit decoders decode 8-bit per PROTOCOL.md).
        let p_sdr8_from_10 = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 60,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: vec![hevc_444, hevc_10, av1_10],
            hdr_active: false,
            prefer_8bit_sdr: true,
        });
        assert_eq!(p_sdr8_from_10.decoders, vec![av1_8, av1_10, hevc_8, hevc_10]);

        // HDR active overrides prefer_8bit_sdr -> keeps 10-bit ahead of 8-bit.
        let p_hdr = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 60,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: vec![hevc_444, av1_8, av1_10, hevc_8, hevc_10],
            hdr_active: true,
            prefer_8bit_sdr: true,
        });
        assert_eq!(p_hdr.decoders, vec![av1_10, av1_8, hevc_10, hevc_8]);

        // 8-bit-only device never invents 10-bit modes even when HDR is set.
        let p_8only = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 60,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: vec![hevc_8, av1_8],
            hdr_active: true,
            prefer_8bit_sdr: false,
        });
        assert_eq!(p_8only.decoders, vec![av1_8, hevc_8]);

        // No AV1 available -> HEVC 4:2:0 first.
        let p_no_av1 = compute_gaming_plan(&GamingPlanInput {
            width: 1920,
            height: 1080,
            refresh: 60,
            rtt_us: 25_000,
            current_bitrate_limit: 0,
            available_decoders: vec![hevc_444, hevc_10],
            hdr_active: false,
            prefer_8bit_sdr: true,
        });
        assert_eq!(p_no_av1.decoders, vec![hevc_8, hevc_10]);
    }

    #[test]
    fn effective_rtt_us_ignores_lan_connect_burst_and_preserves_real_wan_and_congestion() {
        // Verified LAN (< 5 ms min) with healthy latest pong (< 8 ms) ignores poisoned P50.
        assert_eq!(effective_rtt_us(280, 230_000, 310), 310);
        assert_eq!(effective_rtt_us(4_999, 35_000, 7_999), 7_999);

        // Sustained LAN congestion/bufferbloat (latest >= 8 ms) preserves P50.
        assert_eq!(effective_rtt_us(280, 230_000, 8_000), 230_000);
        assert_eq!(effective_rtt_us(280, 18_000, 14_000), 18_000);

        // Real WAN (min >= 5 ms) always prefers P50 even on one lucky fast pong.
        assert_eq!(effective_rtt_us(5_000, 25_000, 3_000), 25_000);
        assert_eq!(effective_rtt_us(22_000, 31_000, 7_500), 31_000);

        // Missing/zero fallbacks.
        assert_eq!(effective_rtt_us(0, 12_000, 400), 12_000);
        assert_eq!(effective_rtt_us(0, 0, 400), 400);
        assert_eq!(effective_rtt_us(280, 0, 0), 280);
        assert_eq!(effective_rtt_us(280, 350, 0), 350);
        assert_eq!(effective_rtt_us(0, 0, 0), 0);
    }
}
