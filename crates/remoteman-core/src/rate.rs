//! The bitrate following the network (docs/PROTOCOL.md, "Settings"): the host's picture is
//! encoded at a *target* that reacts to both frame losses and proactive network congestion signals
//! (queuing delay gradient, ECN, transport bandwidth estimate, pacer dwell, and FEC repair rate),
//! climbing back smoothly once the path is clean. The ceiling is what the client asked for with
//! `configure` (or the host's own default); the target never goes above it.
//!
//! Desktop sessions use loss reports and a timer. Gaming sessions also feed
//! [`RateController::observe_network`] and let it drive recovery once telemetry arrives.

use std::time::{Duration, Instant};

/// What a loss event multiplies the target by.
pub const CUT_PERCENT: u64 = 80;
/// Loss events closer together than this count as one (a client repeats `lost` every 40 ms
/// until the host has answered, and that answer takes a round trip and an encode).
pub const CUT_GAP_MS: u64 = 500;
/// The target never goes below this, or below [`FLOOR_PERCENT`] of the ceiling on LAN, whichever
/// is more (and never above the ceiling).
pub const FLOOR_BPS: u32 = 2_000_000;
pub const FLOOR_PERCENT: u64 = 15;
/// No loss for this long, and the target starts to climb (legacy `tick` path).
pub const CLEAN_MS: u64 = 2_000;
/// A climb is a step this often, each one this much: about 6% a second (legacy `tick` path).
pub const RAISE_EVERY_MS: u64 = 500;
pub const RAISE_PERCENT: u64 = 103;

/// Minimum RTT above which WAN mode is automatically enabled (5 ms).
pub const WAN_AUTO_DETECT_RTT_US: u64 = 5_000;
/// Minimum RTT threshold for WAN gentle start on a fresh connection (6 ms).
pub const WAN_GENTLE_START_RTT_US: u64 = 6_000;
/// Maximum initial bitrate on a fresh WAN connection before fast-probing (30 Mbps).
pub const WAN_GENTLE_START_BPS: u32 = 30_000_000;
/// Lower bound on the WAN minimum bitrate floor (4 Mbps, unless the configured ceiling is lower).
pub const WAN_FLOOR_MIN_BPS: u32 = 4_000_000;
/// Upper bound on the WAN minimum bitrate floor (6 Mbps).
pub const WAN_FLOOR_CAP_BPS: u32 = 6_000_000;

/// Proactive cut factor (12% cut) on sustained queuing delay, pacer stall, or ECN CE.
pub const PROACTIVE_CUT_PERCENT: u64 = 88;
/// Minimum spacing between proactive cuts.
pub const PROACTIVE_CUT_DEBOUNCE: Duration = Duration::from_millis(350);
/// Sustained EWMA queuing delay threshold for a proactive cut while actively streaming (22 ms).
pub const QDELAY_CUT_US: u64 = 22_000;
/// EWMA queuing delay threshold above which transport bandwidth capping engages (16 ms).
pub const QDELAY_CAP_US: u64 = 16_000;
/// Maximum EWMA queuing delay allowed during WAN fast-probe (12 ms).
pub const QDELAY_FAST_PROBE_MAX_US: u64 = 12_000;
/// Maximum EWMA queuing delay considered clean for normal recovery climbs (10 ms, tolerating
/// normal 4-9 ms Wi-Fi and QUIC `max_ack_delay` baseline jitter on WAN links).
pub const QDELAY_CLEAN_US: u64 = 10_000;
/// Pacer dwell time threshold indicating real outgoing queue buildup (20 ms).
pub const PACER_DWELL_CUT_US: u64 = 20_000;
/// Pacer dwell time threshold for desktop mode backpressure backoff (40 ms).
pub const DESKTOP_PACER_DWELL_CUT_US: u64 = 40_000;
/// Maximum pacer dwell time considered clean for recovery climbs and fast-probe (15 ms, leaving
/// headroom above 60 Hz sub-frame pacing spread and OS timer slack).
pub const PACER_DWELL_CLEAN_US: u64 = 15_000;
/// Minimum fraction of `target` (%) the sender must actually be emitting before delay-only or
/// transport-cap cuts engage (below this, the encoder is app-limited on idle/low-motion frames).
pub const APP_LIMITED_SEND_PERCENT: u64 = 45;
/// Minimum video packets sent in an observation window before delay-only or transport-cap cuts
/// engage.
pub const APP_LIMITED_MIN_PACKETS: u32 = 8;
/// Fast-probe climb cadence and step during WAN gentle start (+12% every 350 ms).
pub const FAST_PROBE_EVERY: Duration = Duration::from_millis(350);
pub const FAST_PROBE_PERCENT: u64 = 112;
/// Steady recovery climb cadence and step when clean (+5% every 400 ms).
pub const RECOVERY_EVERY: Duration = Duration::from_millis(400);
pub const RECOVERY_PERCENT: u64 = 105;
/// Brief clean hold after congestion before resuming recovery climbs.
pub const CONGESTION_HOLD: Duration = Duration::from_millis(1_000);

const FEC_WINDOW_LEN: usize = 8;
const FEC_MIN_PACKETS: u64 = 20;

/// Periodic network telemetry fed into [`RateController::observe_network`].
#[derive(Clone, Copy, Debug, Default)]
pub struct NetworkSignal {
    pub min_rtt_us: u64,
    pub smoothed_rtt_us: u64,
    pub queuing_delay_us: u64,
    pub estimated_bps: u64,
    pub ecn_ce_delta: u64,
    pub pacer_dwell_us: u64,
    pub fec_repaired_delta: u32,
    pub packets_sent_delta: u32,
    /// Measured outgoing video send bitrate over the observation window in bits/sec
    /// (`0` when idle or not measured).
    pub actual_bps: u64,
    /// True when the transport congestion controller reports the sender is application-limited
    /// (not filling CWND, so `estimated_bps` is not a hard bottleneck cap).
    pub app_limited: bool,
}

/// High-level adaptation phase of [`RateController`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RateState {
    /// Probing quickly up from WAN gentle start (+12% every 350 ms) while queuing delay stays flat.
    FastProbe,
    /// Normal tracking and smooth recovery (+5% every 400 ms when clean).
    #[default]
    Steady,
    /// Holding bitrate steady due to early warning (e.g. elevated FEC repairs or rising delay).
    Hold,
    /// Backing off proactively to drain queuing delay or ECN congestion.
    Draining,
}

#[derive(Debug, Clone)]
pub struct RateController {
    ceiling: u32,
    target: u32,
    /// When the last loss event was seen (even one that cut nothing), in ms.
    last_loss: Option<u64>,
    /// When the target last changed via legacy `loss`/`tick`, in ms.
    last_change: Option<u64>,
    /// Whether WAN floor and proactive congestion logic are active.
    wan_mode: bool,
    /// Whether [`Self::apply_wan_gentle_start`] has already run on this connection.
    gentle_start_applied: bool,
    /// Current adaptation state for `observe_network`.
    state: RateState,
    /// EWMA-smoothed queuing delay in microseconds (alpha = 0.25).
    ewma_qdelay_us: u64,
    /// Recent sliding window of `(fec_repaired_delta, packets_sent_delta)`.
    fec_window: [(u32, u32); FEC_WINDOW_LEN],
    fec_head: usize,
    fec_len: usize,
    /// Timestamps for `observe_network` pacing and debouncing.
    last_obs_cut: Option<Instant>,
    last_obs_raise: Option<Instant>,
    last_obs_congestion: Option<Instant>,
    /// Set by `loss()` so `observe_network()` honours loss cooldowns even across clock domains.
    pending_loss: bool,
    /// Whether `observe_network()` is driving this controller.
    has_observations: bool,
}

impl RateController {
    /// Start at the ceiling, which must be above 0.
    pub fn new(ceiling: u32) -> Self {
        Self {
            ceiling,
            target: ceiling,
            last_loss: None,
            last_change: None,
            wan_mode: false,
            gentle_start_applied: false,
            state: RateState::Steady,
            ewma_qdelay_us: 0,
            fec_window: [(0, 0); FEC_WINDOW_LEN],
            fec_head: 0,
            fec_len: 0,
            last_obs_cut: None,
            last_obs_raise: None,
            last_obs_congestion: None,
            pending_loss: false,
            has_observations: false,
        }
    }

    pub fn target(&self) -> u32 {
        self.target
    }

    pub fn ceiling(&self) -> u32 {
        self.ceiling
    }

    /// Update the configured ceiling bitrate. Clamps the current target if it exceeds the new
    /// ceiling or sits below the new floor.
    pub fn set_ceiling(&mut self, ceiling: u32) {
        self.ceiling = ceiling;
        if self.target > self.ceiling {
            self.target = self.ceiling;
        }
        let floor = self.floor();
        if self.target < floor {
            self.target = floor;
        }
    }

    /// Explicitly enable or disable WAN mode (lowers the minimum bitrate floor from 15% of ceiling
    /// down to `min(ceiling, clamp(ceiling / 10, 4 Mbps, 6 Mbps))`).
    pub fn set_wan_mode(&mut self, enabled: bool) {
        self.wan_mode = enabled;
    }

    pub fn is_wan_mode(&self) -> bool {
        self.wan_mode
    }

    pub fn state(&self) -> RateState {
        self.state
    }

    pub fn ewma_queuing_delay_us(&self) -> u64 {
        self.ewma_qdelay_us
    }

    /// Minimum allowed bitrate target. In LAN mode this is `max(2 Mbps, 15% * ceiling)` capped at
    /// `ceiling`. In WAN mode it is `min(ceiling, clamp(ceiling / 10, 4 Mbps, 6 Mbps))`, so a
    /// 150 Mbps Automatic ceiling can gracefully drop down to 6 Mbps on constrained Internet links
    /// while a 25 Mbps Gaming ceiling never collapses below 4 Mbps.
    pub fn floor(&self) -> u32 {
        if self.wan_mode {
            self.ceiling
                .min((self.ceiling / 10).clamp(WAN_FLOOR_MIN_BPS, WAN_FLOOR_CAP_BPS))
        } else {
            ((self.ceiling as u64 * FLOOR_PERCENT / 100) as u32)
                .max(FLOOR_BPS)
                .min(self.ceiling)
        }
    }

    /// On a fresh WAN connection (`min_rtt_us >= 6_000`), cap the initial target at
    /// `min(ceiling, 30 Mbps)` and enter [`RateState::FastProbe`] so the controller discovers a
    /// 60–100 Mbps WAN link in ~2–3 s without cold-blasting 150 Mbps into a slower ISP.
    pub fn apply_wan_gentle_start(&mut self, min_rtt_us: u64) -> Option<u32> {
        if min_rtt_us < WAN_GENTLE_START_RTT_US {
            return None;
        }
        self.wan_mode = true;
        if self.gentle_start_applied {
            return None;
        }
        self.gentle_start_applied = true;
        let start = self.ceiling.min(WAN_GENTLE_START_BPS);
        if start < self.target {
            self.target = start;
            self.state = RateState::FastProbe;
            self.last_obs_raise = None;
            return Some(self.target);
        }
        None
    }

    /// The client reported lost frames. Returns the new target if it changed.
    pub fn loss(&mut self, now_ms: u64) -> Option<u32> {
        self.last_loss = Some(now_ms);
        self.pending_loss = true;
        if self.state == RateState::FastProbe {
            self.state = RateState::Steady;
        }
        if self.last_change.is_some_and(|t| now_ms.saturating_sub(t) < CUT_GAP_MS) && self.target < self.ceiling {
            return None;
        }
        let target = ((self.target as u64 * CUT_PERCENT / 100) as u32).max(self.floor());
        if target >= self.target {
            return None;
        }
        self.target = target;
        self.last_change = Some(now_ms);
        Some(target)
    }

    /// Periodic recovery for desktops and for games before the first network sample.
    /// After that sample, only `observe_network` drives the gaming recovery clock.
    pub fn tick(&mut self, now_ms: u64) -> Option<u32> {
        if self.has_observations || self.target >= self.ceiling {
            return None;
        }
        if self.last_loss.is_some_and(|t| now_ms.saturating_sub(t) < CLEAN_MS)
            || self.last_change.is_some_and(|t| now_ms.saturating_sub(t) < RAISE_EVERY_MS)
        {
            return None;
        }
        self.target = ((self.target as u64 * RAISE_PERCENT / 100) as u32)
            .max(self.target + 1)
            .min(self.ceiling);
        self.last_change = Some(now_ms);
        Some(self.target)
    }

    /// React to severe outgoing pacer stalls or ECN congestion marks during desktop sessions
    /// without reacting to idle/low-motion RTT jitter. Shares `last_loss` with [`Self::tick`] so
    /// desktop bitrate recovers automatically after `CLEAN_MS` once the stall clears.
    pub fn observe_desktop_backpressure(
        &mut self,
        pacer_dwell_us: u64,
        ecn_ce_delta: u64,
        now_ms: u64,
    ) -> Option<u32> {
        if pacer_dwell_us <= DESKTOP_PACER_DWELL_CUT_US && ecn_ce_delta == 0 {
            return None;
        }
        if self.last_loss.is_some_and(|t| now_ms.saturating_sub(t) < CUT_GAP_MS) {
            return None;
        }
        self.last_loss = Some(now_ms);
        let next = ((self.target as u64 * PROACTIVE_CUT_PERCENT / 100) as u32)
            .max(self.floor())
            .min(self.ceiling);
        if next == self.target {
            return None;
        }
        self.target = next;
        self.last_change = Some(now_ms);
        Some(next)
    }

    /// Observe periodic transport, queuing-delay, pacer, ECN, and FEC telemetry. Returns the new
    /// target bitrate in bits/sec if it changed.
    pub fn observe_network(&mut self, sig: NetworkSignal, now: Instant) -> Option<u32> {
        self.has_observations = true;
        if sig.min_rtt_us >= WAN_AUTO_DETECT_RTT_US {
            self.wan_mode = true;
        }

        if self.pending_loss {
            self.pending_loss = false;
            self.last_obs_congestion = Some(now);
            self.last_obs_cut = Some(now);
            if self.state == RateState::FastProbe {
                self.state = RateState::Steady;
            }
        }

        // Update EWMA queuing delay (alpha = 0.25). Prefer the transport's direct `queuing_delay_us`
        // (`latest_rtt - min_rtt`) when present rather than blindly taking `.max(smoothed_rtt - min_rtt)`,
        // which biases upward from EWMA lag and QUIC `max_ack_delay` variance on Wi-Fi/WAN links.
        let sample_qdelay = if sig.queuing_delay_us > 0 {
            sig.queuing_delay_us
        } else if sig.min_rtt_us > 0 {
            sig.smoothed_rtt_us.saturating_sub(sig.min_rtt_us)
        } else {
            0
        };
        self.ewma_qdelay_us =
            (self.ewma_qdelay_us.saturating_mul(3).saturating_add(sample_qdelay)) / 4;

        // Track recent FEC repair ratio across a sliding observation window.
        if sig.packets_sent_delta > 0 || sig.fec_repaired_delta > 0 {
            self.fec_window[self.fec_head] = (sig.fec_repaired_delta, sig.packets_sent_delta);
            self.fec_head = (self.fec_head + 1) % FEC_WINDOW_LEN;
            if self.fec_len < FEC_WINDOW_LEN {
                self.fec_len += 1;
            }
        }
        let fec_warning = self.fec_repair_warning(&sig);

        let floor = self.floor();
        let can_cut = self
            .last_obs_cut
            .is_none_or(|t| now.saturating_duration_since(t) >= PROACTIVE_CUT_DEBOUNCE);
        let pacer_dwell_us = if sig.packets_sent_delta == 0 {
            0
        } else {
            sig.pacer_dwell_us
        };

        // App-limited guard: when the encoder is only emitting idle/low-motion traffic (< 45% of
        // target or < 8 packets in the window), cutting `target` does not drain the path; ignore
        // delay-only Wi-Fi jitter and `estimated_bps` caps while still reacting immediately to
        // real ECN CE marks, pacer queue buildup (> 20 ms), or frame `loss()`.
        let low_send_rate = sig.packets_sent_delta < APP_LIMITED_MIN_PACKETS
            || (sig.actual_bps > 0
                && sig.actual_bps.saturating_mul(100)
                    < (self.target as u64).saturating_mul(APP_LIMITED_SEND_PERCENT));
        let transport_app_limited = low_send_rate || sig.app_limited;

        // 1. Proactive congestion triggers: sustained active queuing delay, pacer buildup, or ECN CE.
        let delay_congested = !low_send_rate && self.ewma_qdelay_us > QDELAY_CUT_US;
        let proactive_congested =
            delay_congested || pacer_dwell_us > PACER_DWELL_CUT_US || sig.ecn_ce_delta > 0;

        // 2. Transport bandwidth cap: target exceeds 1.15x estimated bandwidth while actively
        //    streaming (not app-limited) and queuing delay is elevated (> 16 ms).
        let transport_exceeded = !transport_app_limited
            && sig.estimated_bps > 0
            && (self.target as u64).saturating_mul(100) > sig.estimated_bps.saturating_mul(115)
            && self.ewma_qdelay_us > QDELAY_CAP_US;

        if proactive_congested || transport_exceeded {
            self.last_obs_congestion = Some(now);
            self.state = RateState::Draining;
            if !can_cut {
                return None;
            }
            let mut desired = self.target;
            if proactive_congested {
                let cut = ((self.target as u64 * PROACTIVE_CUT_PERCENT / 100) as u32).max(floor);
                desired = desired.min(cut);
            }
            if transport_exceeded {
                let cap = ((sig.estimated_bps.saturating_mul(90) / 100).min(u32::MAX as u64) as u32)
                    .max(floor);
                if cap < self.target {
                    // Blend smoothly halfway toward 0.90 * estimated_bps, and at least as much as a
                    // proactive cut so sustained drops converge quickly without abrupt cliffs.
                    let half = ((self.target as u64 + cap as u64) / 2) as u32;
                    let step = half.min((self.target as u64 * PROACTIVE_CUT_PERCENT / 100) as u32);
                    desired = desired.min(step.max(cap).max(floor));
                }
            }
            if desired < self.target {
                self.target = desired;
                self.last_obs_cut = Some(now);
                self.last_obs_raise = Some(now);
                return Some(self.target);
            }
            return None;
        }

        // 3. FEC repair early warning: hold climb instead of probing blindly into frame loss.
        let delay_elevated = self.ewma_qdelay_us >= QDELAY_CLEAN_US
            || sample_qdelay >= QDELAY_FAST_PROBE_MAX_US
            || pacer_dwell_us > 8_000;
        if fec_warning && (delay_elevated || self.fec_repair_severe()) {
            self.state = RateState::Hold;
            self.last_obs_raise = Some(now);
            return None;
        }

        // Exit Draining/Hold once the queue settles cleanly.
        if matches!(self.state, RateState::Draining | RateState::Hold)
            && self.ewma_qdelay_us < QDELAY_CLEAN_US
            && pacer_dwell_us <= PACER_DWELL_CLEAN_US
            && !fec_warning
        {
            self.state = RateState::Steady;
        }

        if self.target >= self.ceiling {
            self.state = RateState::Steady;
            return None;
        }

        // 4. Fast-probe climb during WAN gentle start (+12% every 350 ms while delay stays clean).
        if self.state == RateState::FastProbe {
            if self.ewma_qdelay_us >= QDELAY_FAST_PROBE_MAX_US
                || sample_qdelay >= QDELAY_CUT_US
                || pacer_dwell_us > PACER_DWELL_CLEAN_US
                || fec_warning
            {
                self.state = RateState::Hold;
                self.last_obs_raise = Some(now);
                return None;
            }
            let Some(last_raise) = self.last_obs_raise else {
                // Record baseline observation time so the first fast-probe step waits one full
                // 350 ms interval of confirmed flat delay.
                self.last_obs_raise = Some(now);
                return None;
            };
            if now.saturating_duration_since(last_raise) < FAST_PROBE_EVERY {
                return None;
            }
            let next = ((self.target as u64 * FAST_PROBE_PERCENT / 100) as u32)
                .max(self.target.saturating_add(1))
                .min(self.ceiling);
            self.target = next;
            self.last_obs_raise = Some(now);
            if self.target >= self.ceiling {
                self.state = RateState::Steady;
            }
            return Some(self.target);
        }

        // 5. Smooth recovery climb (+5% every 400 ms when clean & EWMA queuing delay < 10 ms).
        //    Do not probe upward on a tick carrying a transient >= 16 ms queuing spike.
        if self.ewma_qdelay_us >= QDELAY_CLEAN_US
            || sample_qdelay >= QDELAY_CAP_US
            || pacer_dwell_us > PACER_DWELL_CLEAN_US
            || fec_warning
        {
            return None;
        }
        if self
            .last_obs_congestion
            .is_some_and(|t| now.saturating_duration_since(t) < CONGESTION_HOLD)
        {
            return None;
        }
        let Some(last_raise) = self.last_obs_raise else {
            self.last_obs_raise = Some(now);
            return None;
        };
        if now.saturating_duration_since(last_raise) < RECOVERY_EVERY {
            return None;
        }
        let next = ((self.target as u64 * RECOVERY_PERCENT / 100) as u32)
            .max(self.target.saturating_add(1))
            .min(self.ceiling);
        if next > self.target {
            self.target = next;
            self.last_obs_raise = Some(now);
            return Some(self.target);
        }
        None
    }

    fn fec_window_totals(&self) -> (u64, u64) {
        let mut repaired = 0u64;
        let mut sent = 0u64;
        for &(r, s) in &self.fec_window[..self.fec_len] {
            repaired = repaired.saturating_add(r as u64);
            sent = sent.saturating_add(s as u64);
        }
        (repaired, sent)
    }

    fn fec_repair_warning(&self, sig: &NetworkSignal) -> bool {
        let tick_warn = sig.packets_sent_delta as u64 >= FEC_MIN_PACKETS
            && (sig.fec_repaired_delta as u64).saturating_mul(100)
                > (sig.packets_sent_delta as u64).saturating_mul(2);
        let (repaired, sent) = self.fec_window_totals();
        let window_warn = sent >= FEC_MIN_PACKETS && repaired.saturating_mul(100) > sent.saturating_mul(2);
        tick_warn || window_warn
    }

    fn fec_repair_severe(&self) -> bool {
        let (repaired, sent) = self.fec_window_totals();
        sent >= FEC_MIN_PACKETS && repaired.saturating_mul(100) > sent.saturating_mul(5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loss_cuts_by_a_fifth_and_repeats_within_half_a_second_count_once() {
        let mut c = RateController::new(40_000_000);
        assert_eq!(c.loss(1000), Some(32_000_000));
        assert_eq!(c.loss(1040), None);
        assert_eq!(c.loss(1400), None);
        assert_eq!(c.target(), 32_000_000);
        assert_eq!(c.loss(1500), Some(25_600_000));
    }

    #[test]
    fn the_target_stops_at_the_floor() {
        let mut c = RateController::new(40_000_000);
        let mut t = 0;
        for _ in 0..50 {
            t += 600;
            c.loss(t);
        }
        // 15% of 40 Mbit/s.
        assert_eq!(c.target(), 6_000_000);
        let mut small = RateController::new(8_000_000);
        for i in 0..50 {
            small.loss(i * 600);
        }
        assert_eq!(small.target(), 2_000_000);
        // A ceiling below the floor is the floor.
        let mut tiny = RateController::new(1_000_000);
        assert_eq!(tiny.loss(0), None);
        assert_eq!(tiny.target(), 1_000_000);
    }

    #[test]
    fn it_climbs_back_only_after_a_clean_stretch_and_stops_at_the_ceiling() {
        let mut c = RateController::new(20_000_000);
        c.loss(0);
        assert_eq!(c.target(), 16_000_000);
        // Not for the first two seconds.
        for t in (0..2000).step_by(250) {
            assert_eq!(c.tick(t), None, "at {t}");
        }
        assert_eq!(c.tick(2000), Some(16_480_000));
        // No faster than a step each half second.
        assert_eq!(c.tick(2250), None);
        assert_eq!(c.tick(2500), Some(16_974_400));
        // A loss during the climb cuts again and starts the wait over.
        let cut = c.loss(3000).unwrap();
        assert!(cut < 16_974_400);
        assert_eq!(c.tick(4900), None);
        // Left alone it gets all the way back, and no further.
        let mut t = 5000;
        while c.target() < 20_000_000 {
            c.tick(t);
            t += 250;
            assert!(t < 120_000, "never got back");
        }
        assert_eq!(c.target(), 20_000_000);
        assert_eq!(c.tick(t + 10_000), None);
    }

    #[test]
    fn a_cut_after_a_long_clean_run_at_the_ceiling_is_not_held_back_by_the_gap() {
        let mut c = RateController::new(10_000_000);
        assert_eq!(c.loss(100), Some(8_000_000));
        // Climbed all the way back, then another loss right at a step.
        let mut t = 100;
        while c.target() < 10_000_000 {
            t += 250;
            c.tick(t);
        }
        assert_eq!(c.loss(t + 1), Some(8_000_000));
    }

    #[test]
    fn wan_floor_keeps_usable_4_to_6_mbps_band_instead_of_legacy_22_5_or_2_mbps() {
        let mut auto_150 = RateController::new(150_000_000);
        // LAN mode preserves legacy 15% floor (22.5 Mbps).
        assert_eq!(auto_150.floor(), 22_500_000);
        // WAN mode drops floor to 6 Mbps (150M / 10 clamped to [4M, 6M]).
        auto_150.set_wan_mode(true);
        assert_eq!(auto_150.floor(), 6_000_000);
        let mut t = 0;
        for _ in 0..80 {
            t += 600;
            auto_150.loss(t);
        }
        assert_eq!(auto_150.target(), 6_000_000);

        let mut gaming_80 = RateController::new(80_000_000);
        gaming_80.set_wan_mode(true);
        assert_eq!(gaming_80.floor(), 6_000_000);

        let mut mid_50 = RateController::new(50_000_000);
        mid_50.set_wan_mode(true);
        assert_eq!(mid_50.floor(), 5_000_000);

        let mut gaming_25 = RateController::new(25_000_000);
        gaming_25.set_wan_mode(true);
        assert_eq!(gaming_25.floor(), 4_000_000);

        let mut low_20 = RateController::new(20_000_000);
        low_20.set_wan_mode(true);
        assert_eq!(low_20.floor(), 4_000_000);

        // Explicit tiny ceiling below 4 Mbps is still respected.
        let mut tiny = RateController::new(1_500_000);
        tiny.set_wan_mode(true);
        assert_eq!(tiny.floor(), 1_500_000);
    }

    #[test]
    fn wan_gentle_start_converges_smoothly_on_35_mbps_link_without_loss() {
        let mut c = RateController::new(150_000_000);
        // LAN RTT does not trigger gentle start.
        assert_eq!(c.apply_wan_gentle_start(2_000), None);
        assert_eq!(c.target(), 150_000_000);

        // Fresh WAN RTT (30 ms) caps initial bitrate at 30 Mbps and starts fast-probe.
        assert_eq!(c.apply_wan_gentle_start(30_000), Some(30_000_000));
        assert_eq!(c.state(), RateState::FastProbe);
        assert!(c.is_wan_mode());

        // Simulate a 35 Mbps WAN bottleneck with a 60 ms router buffer (no packet loss expected).
        let link_bps: f64 = 35_000_000.0;
        let buffer_bits: f64 = link_bps * 0.060;
        let mut queue_bits: f64 = 0.0;
        let mut packet_losses = 0u32;
        let mut now = Instant::now();
        let step_ms = 100u64;
        let mut targets = Vec::new();

        for _ in 0..80 {
            let sent_bits = c.target() as f64 * (step_ms as f64 / 1000.0);
            let drained_bits = link_bps * (step_ms as f64 / 1000.0);
            queue_bits = (queue_bits + sent_bits - drained_bits).max(0.0);
            if queue_bits > buffer_bits {
                packet_losses += 1;
                queue_bits = buffer_bits;
            }
            let qdelay_us = (queue_bits / link_bps * 1_000_000.0) as u64;
            let sig = NetworkSignal {
                min_rtt_us: 30_000,
                smoothed_rtt_us: 30_000 + qdelay_us,
                queuing_delay_us: qdelay_us,
                estimated_bps: link_bps as u64,
                ecn_ce_delta: 0,
                pacer_dwell_us: 8_000,
                fec_repaired_delta: 0,
                packets_sent_delta: 200,
                actual_bps: c.target() as u64,
                app_limited: false,
            };
            c.observe_network(sig, now);
            targets.push(c.target());
            now += Duration::from_millis(step_ms);
        }

        // Zero router buffer overflows (no loss sawtooth!).
        assert_eq!(packet_losses, 0, "unexpected buffer overflow on 35 Mbps link");
        // Converged close to the 35 Mbps link without cold-blasting 150 Mbps.
        let max_target = *targets.iter().max().unwrap();
        let final_target = *targets.last().unwrap();
        assert!(max_target <= 45_000_000, "overshot too high: {max_target}");
        assert!(
            (28_000_000..=38_000_000).contains(&final_target),
            "did not settle near 35 Mbps link: {final_target}"
        );
    }

    #[test]
    fn wan_gentle_start_discovers_80_mbps_link_within_three_seconds() {
        let mut c = RateController::new(150_000_000);
        assert_eq!(c.apply_wan_gentle_start(25_000), Some(30_000_000));

        let mut now = Instant::now();
        // 3.0 s of clean flat delay (< 6 ms) at 100 ms observation cadence.
        for _ in 0..=30 {
            let sig = NetworkSignal {
                min_rtt_us: 25_000,
                smoothed_rtt_us: 26_000,
                queuing_delay_us: 1_000,
                estimated_bps: 100_000_000,
                ecn_ce_delta: 0,
                pacer_dwell_us: 8_000,
                fec_repaired_delta: 0,
                packets_sent_delta: 250,
                actual_bps: c.target() as u64,
                app_limited: false,
            };
            c.observe_network(sig, now);
            now += Duration::from_millis(100);
        }
        // 30 Mbps * 1.12^8 ≈ 74.3 Mbps within 3 seconds.
        assert!(
            c.target() >= 65_000_000,
            "fast-probe too slow on clean WAN link: {}",
            c.target()
        );
    }

    #[test]
    fn sudden_drop_from_60_to_25_mbps_cuts_proactively_via_delay_and_ecn() {
        let mut c = RateController::new(60_000_000);
        c.set_wan_mode(true);
        let mut now = Instant::now();

        // Warm up cleanly at 60 Mbps.
        for _ in 0..5 {
            let sig = NetworkSignal {
                min_rtt_us: 28_000,
                smoothed_rtt_us: 29_000,
                queuing_delay_us: 1_000,
                estimated_bps: 60_000_000,
                packets_sent_delta: 300,
                actual_bps: 58_000_000,
                ..Default::default()
            };
            assert_eq!(c.observe_network(sig, now), None);
            now += Duration::from_millis(100);
        }
        assert_eq!(c.target(), 60_000_000);

        // Link capacity drops suddenly to 25 Mbps: queuing delay rises and ECN CE marks arrive.
        let mut cuts = 0u32;
        for step in 0..20 {
            let sig = NetworkSignal {
                min_rtt_us: 28_000,
                smoothed_rtt_us: 52_000,
                queuing_delay_us: 24_000,
                estimated_bps: 25_000_000,
                ecn_ce_delta: if step % 4 == 0 { 1 } else { 0 },
                pacer_dwell_us: 18_000,
                packets_sent_delta: 200,
                actual_bps: c.target() as u64,
                app_limited: false,
                ..Default::default()
            };
            if c.observe_network(sig, now).is_some() {
                cuts += 1;
            }
            now += Duration::from_millis(100);
        }

        assert!(cuts >= 3, "expected proactive cuts on sudden drop, got {cuts}");
        // Should have converged close to 0.90 * 25 Mbps = 22.5 Mbps without any `loss()` call.
        assert!(
            c.target() <= 27_000_000 && c.target() >= 20_000_000,
            "expected proactive convergence near 22.5-25 Mbps, got {}",
            c.target()
        );
    }

    #[test]
    fn single_20ms_wifi_jitter_spike_does_not_falsely_cut_bitrate() {
        let mut c = RateController::new(50_000_000);
        c.set_wan_mode(true);
        let mut now = Instant::now();

        // Establish steady 1 ms baseline queuing delay while actively streaming at 50 Mbps.
        for _ in 0..10 {
            let sig = NetworkSignal {
                min_rtt_us: 18_000,
                smoothed_rtt_us: 19_000,
                queuing_delay_us: 1_000,
                estimated_bps: 55_000_000,
                pacer_dwell_us: 6_000,
                packets_sent_delta: 200,
                actual_bps: 48_000_000,
                ..Default::default()
            };
            assert_eq!(c.observe_network(sig, now), None);
            now += Duration::from_millis(100);
        }

        // Single 20 ms Wi-Fi jitter spike: EWMA rises only to ~5.75 ms (< 22 ms threshold).
        let spike = NetworkSignal {
            min_rtt_us: 18_000,
            smoothed_rtt_us: 20_000,
            queuing_delay_us: 20_000,
            estimated_bps: 55_000_000,
            pacer_dwell_us: 9_000,
            packets_sent_delta: 200,
            actual_bps: 48_000_000,
            ..Default::default()
        };
        assert_eq!(c.observe_network(spike, now), None);
        assert_eq!(c.target(), 50_000_000);
        assert!(c.ewma_queuing_delay_us() < QDELAY_CUT_US);

        // Immediately returns to clean 1 ms baseline.
        for _ in 0..5 {
            now += Duration::from_millis(100);
            let clean = NetworkSignal {
                min_rtt_us: 18_000,
                smoothed_rtt_us: 19_000,
                queuing_delay_us: 1_000,
                estimated_bps: 55_000_000,
                pacer_dwell_us: 6_000,
                packets_sent_delta: 200,
                actual_bps: 48_000_000,
                ..Default::default()
            };
            assert_eq!(c.observe_network(clean, now), None);
        }
        assert_eq!(c.target(), 50_000_000);
    }

    #[test]
    fn fec_repair_early_warning_holds_climb_when_delay_is_elevated() {
        let mut c = RateController::new(80_000_000);
        c.set_wan_mode(true);
        c.loss(0); // Drop to 64 Mbps so there is headroom to climb.
        let mut now = Instant::now();
        // Clear pending loss cooldown and settle cleanly.
        let clean = NetworkSignal {
            min_rtt_us: 25_000,
            smoothed_rtt_us: 26_000,
            queuing_delay_us: 1_000,
            packets_sent_delta: 100,
            ..Default::default()
        };
        c.observe_network(clean, now);
        now += Duration::from_millis(1_500);

        // Elevated queuing delay (6 ms, below 12 ms cut threshold) + 4% FEC repair rate -> Hold!
        let before = c.target();
        for _ in 0..10 {
            let warn = NetworkSignal {
                min_rtt_us: 25_000,
                smoothed_rtt_us: 31_000,
                queuing_delay_us: 6_000,
                pacer_dwell_us: 9_000,
                fec_repaired_delta: 4,
                packets_sent_delta: 100,
                ..Default::default()
            };
            assert_eq!(c.observe_network(warn, now), None);
            assert_eq!(c.state(), RateState::Hold);
            now += Duration::from_millis(200);
        }
        assert_eq!(c.target(), before);

        // Once clean with 0 repairs and < 4 ms delay, controller exits Hold and resumes +5% climb.
        let mut climbed = false;
        for _ in 0..20 {
            if c.observe_network(clean, now).is_some() {
                climbed = true;
                break;
            }
            now += Duration::from_millis(200);
        }
        assert!(climbed, "expected smooth recovery climb after FEC repairs ceased");
        assert!(c.target() > before);
    }

    #[test]
    fn idle_screen_ignores_stale_pacer_dwell_and_never_cuts_bitrate() {
        let mut c = RateController::new(60_000_000);
        c.set_wan_mode(true);
        let mut now = Instant::now();

        // Still/idle screen (`packets_sent_delta == 0`) with a stale high `pacer_dwell_us` must
        // never trigger proactive -12% cuts or enter Draining.
        for _ in 0..20 {
            let idle = NetworkSignal {
                min_rtt_us: 25_000,
                smoothed_rtt_us: 26_000,
                queuing_delay_us: 1_000,
                estimated_bps: 60_000_000,
                pacer_dwell_us: 40_000,
                packets_sent_delta: 0,
                ..Default::default()
            };
            assert_eq!(c.observe_network(idle, now), None);
            assert_eq!(c.target(), 60_000_000);
            assert_eq!(c.state(), RateState::Steady);
            now += Duration::from_millis(200);
        }

        // Once active traffic resumes with real pacer buildup (`packets_sent_delta > 0`), the
        // proactive -12% cut fires normally.
        let active_stall = NetworkSignal {
            min_rtt_us: 25_000,
            smoothed_rtt_us: 26_000,
            queuing_delay_us: 1_000,
            estimated_bps: 60_000_000,
            pacer_dwell_us: 40_000,
            packets_sent_delta: 120,
            ..Default::default()
        };
        assert_eq!(c.observe_network(active_stall, now), Some(52_800_000));
        assert_eq!(c.state(), RateState::Draining);
    }

    #[test]
    fn wifi_wan_jitter_and_app_limited_idle_never_collapses_gaming_bitrate() {
        // Reproduces live 32 ms Tailnet Wi-Fi Gaming Mode at 25 Mbps during idle/low-motion
        // desktop (0.2-1.2 Mbps actual send rate, 0 packet loss, smoothed RTT 38-41 ms from
        // normal Wi-Fi jitter + QUIC max_ack_delay, and low app-limited `estimated_bps`).
        let mut c = RateController::new(25_000_000);
        assert_eq!(c.apply_wan_gentle_start(32_000), None);
        assert!(c.is_wan_mode());
        assert_eq!(c.target(), 25_000_000);

        let mut now = Instant::now();
        for step in 0..300u32 {
            // Oscillating 6-9 ms Wi-Fi baseline jitter, plus occasional 26 ms Wi-Fi blip while idle.
            let qdelay_us = if step % 40 == 20 {
                26_000
            } else {
                6_000 + (step as u64 % 4) * 1_000
            };
            let actual_bps = 200_000 + (step as u64 % 6) * 200_000; // 0.2 - 1.2 Mbps
            let pkts = if step % 5 == 0 { 4 } else { 18 };
            let sig = NetworkSignal {
                min_rtt_us: 32_000,
                smoothed_rtt_us: 32_000 + qdelay_us.min(9_000),
                queuing_delay_us: qdelay_us,
                estimated_bps: actual_bps,
                ecn_ce_delta: 0,
                pacer_dwell_us: 10_500,
                fec_repaired_delta: 0,
                packets_sent_delta: pkts,
                actual_bps,
                app_limited: true,
            };
            assert_eq!(
                c.observe_network(sig, now),
                None,
                "app-limited idle traffic cut bitrate at step {step}"
            );
            assert_eq!(c.target(), 25_000_000);
            now += Duration::from_millis(200);
        }

        // Also test inferred queuing delay path (`queuing_delay_us == 0`, `smoothed_rtt = 38.5 ms`).
        for _ in 0..50 {
            let sig = NetworkSignal {
                min_rtt_us: 32_000,
                smoothed_rtt_us: 38_547,
                queuing_delay_us: 0,
                estimated_bps: 800_000,
                pacer_dwell_us: 9_000,
                packets_sent_delta: 12,
                actual_bps: 800_000,
                app_limited: true,
                ..Default::default()
            };
            assert_eq!(c.observe_network(sig, now), None);
            assert_eq!(c.target(), 25_000_000);
            now += Duration::from_millis(200);
        }
    }

    #[test]
    fn loss_cut_cleanly_recovers_to_ceiling_under_steady_wifi_jitter() {
        let mut c = RateController::new(25_000_000);
        c.set_wan_mode(true);
        assert_eq!(c.floor(), 4_000_000);

        // Multiple real losses drop target down toward the 4 Mbps floor (never 2 Mbps).
        let mut t_ms = 0u64;
        for _ in 0..10 {
            c.loss(t_ms);
            t_ms += 600;
        }
        assert_eq!(c.target(), 4_000_000);

        // Now run with 0 loss, 0 ECN, normal 60 Hz pacer dwell (11 ms), and steady 7 ms Wi-Fi
        // RTT jitter (`min_rtt = 32 ms`, `smoothed_rtt = 39 ms`). Must recover all the way back
        // to the 25 Mbps ceiling instead of getting trapped at the floor.
        let mut now = Instant::now();
        for _ in 0..150 {
            let sig = NetworkSignal {
                min_rtt_us: 32_000,
                smoothed_rtt_us: 39_000,
                queuing_delay_us: 7_000,
                estimated_bps: 30_000_000,
                ecn_ce_delta: 0,
                pacer_dwell_us: 11_000,
                fec_repaired_delta: 0,
                packets_sent_delta: 80,
                actual_bps: c.target() as u64,
                app_limited: false,
            };
            c.observe_network(sig, now);
            now += Duration::from_millis(200);
        }
        assert_eq!(
            c.target(),
            25_000_000,
            "failed to recover to 25 Mbps under steady 7 ms Wi-Fi jitter: target={}, state={:?}, ewma={}",
            c.target(),
            c.state(),
            c.ewma_queuing_delay_us()
        );
        assert_eq!(c.state(), RateState::Steady);
    }

    #[test]
    fn active_congestion_cuts_reliably_on_sustained_delay_ecn_or_pacer_buildup() {
        // 1. Active streaming near target + sustained >25 ms queuing delay cuts reliably and fast.
        let mut c = RateController::new(25_000_000);
        c.set_wan_mode(true);
        let mut now = Instant::now();
        let mut cuts = 0u32;
        for _ in 0..15 {
            let sig = NetworkSignal {
                min_rtt_us: 32_000,
                smoothed_rtt_us: 60_000,
                queuing_delay_us: 28_000,
                estimated_bps: 14_000_000,
                ecn_ce_delta: 0,
                pacer_dwell_us: 11_000,
                fec_repaired_delta: 0,
                packets_sent_delta: 250,
                actual_bps: (c.target() as u64 * 90) / 100,
                app_limited: false,
            };
            if c.observe_network(sig, now).is_some() {
                cuts += 1;
            }
            now += Duration::from_millis(200);
        }
        assert!(cuts >= 3, "expected fast proactive cuts on sustained active delay, got {cuts}");
        assert!(
            c.target() <= 15_000_000,
            "expected convergence toward ~12.6-14 Mbps bottleneck, got {}",
            c.target()
        );

        // 2. Real ECN CE and real pacer buildup (> 20 ms) STILL cut immediately even when
        //    actual send rate is below 45% of target.
        let mut c_ecn = RateController::new(25_000_000);
        c_ecn.set_wan_mode(true);
        let ecn_sig = NetworkSignal {
            min_rtt_us: 32_000,
            smoothed_rtt_us: 39_000,
            queuing_delay_us: 7_000,
            estimated_bps: 1_000_000,
            ecn_ce_delta: 1,
            pacer_dwell_us: 8_000,
            packets_sent_delta: 10,
            actual_bps: 1_000_000,
            app_limited: true,
            ..Default::default()
        };
        assert_eq!(c_ecn.observe_network(ecn_sig, now), Some(22_000_000));

        let mut c_pacer = RateController::new(25_000_000);
        c_pacer.set_wan_mode(true);
        let pacer_sig = NetworkSignal {
            min_rtt_us: 32_000,
            smoothed_rtt_us: 39_000,
            queuing_delay_us: 7_000,
            estimated_bps: 5_000_000,
            ecn_ce_delta: 0,
            pacer_dwell_us: 25_000,
            packets_sent_delta: 40,
            actual_bps: 5_000_000,
            app_limited: true,
            ..Default::default()
        };
        assert_eq!(c_pacer.observe_network(pacer_sig, now), Some(22_000_000));
    }

    #[test]
    fn desktop_backpressure_cuts_on_severe_pacer_dwell_and_recovers_via_tick() {
        let mut c = RateController::new(100_000_000);
        // Dwell <= 40 ms without ECN CE is ignored in desktop mode.
        assert_eq!(c.observe_desktop_backpressure(40_000, 0, 1_000), None);
        assert_eq!(c.target(), 100_000_000);

        // Severe pacer dwell (> 40 ms) cuts by 12%, debounced by CUT_GAP_MS (500 ms).
        assert_eq!(c.observe_desktop_backpressure(60_000, 0, 1_000), Some(88_000_000));
        assert_eq!(c.observe_desktop_backpressure(60_000, 0, 1_400), None);

        // After 500 ms, ECN CE also triggers a 12% cut.
        assert_eq!(c.observe_desktop_backpressure(0, 1, 1_500), Some(77_440_000));

        // Desktop tick() waits CLEAN_MS (2 s) before climbing back toward ceiling.
        assert_eq!(c.tick(3_000), None);
        assert!(c.tick(3_500).is_some_and(|bps| bps > 77_440_000));
        let mut t = 4_000;
        while c.target() < 100_000_000 {
            c.tick(t);
            t += 500;
            assert!(t < 60_000, "desktop rate never recovered");
        }
        assert_eq!(c.target(), 100_000_000);
    }
}
