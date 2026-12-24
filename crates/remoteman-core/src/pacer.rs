//! Prioritized sub-frame datagram pacer and adaptive FEC policy for WAN and LAN streaming.
//!
//! Video frames are fragmented into tens to hundreds of QUIC datagrams. Dumping a whole frame
//! instantaneously into Quinn's single outgoing datagram FIFO causes ISP/Wi-Fi tail-drops and
//! starves latency-critical audio, cursor, rumble, and control datagrams behind multi-millisecond
//! video bursts.
//!
//! [`DatagramPacer`] is a pure, deterministic state machine with no direct QUIC coupling:
//! - [`Lane::Urgent`] (audio, cursor, rumble, NACK/input) always preempts video with zero pacing
//!   delay, bounded by a drop-oldest ring so stale real-time packets never accumulate.
//! - [`Lane::Video`] adapts its sub-frame pacing profile to live WAN link health:
//!   - On a clean WAN link (`queuing_delay_us < 8_000`, `loss_ppm < 1_000`, `repair_ppm < 5_000`),
//!     each frame spreads across 42% of the frame interval (clamped to 2–7 ms) in micro-batches
//!     of 2–4 datagrams with a 14.4 KiB (`12 × 1200 B`) Quinn queue gate, saving ~3 ms per frame
//!     at 60 fps over conservative pacing while keeping peak burst rate smooth on 50 Mbps uplinks.
//!   - On a degraded or congested WAN link, pacing smoothly falls back to 60% of the frame
//!     interval (clamped to 2–12 ms) in micro-batches of 2–4 datagrams with a shallow 9.6 KiB
//!     (`8 × 1200 B`) Quinn queue gate so unreliable video never starves reliable control streams.
//! - On low-latency LAN links (`min_rtt_us < 3_000`), pacing automatically bypasses with zero
//!   added delay while still letting [`Lane::Urgent`] preempt queued video.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Maximum queued packets in [`Lane::Urgent`] before dropping oldest.
pub const URGENT_CAPACITY: usize = 128;
/// Paths with minimum RTT below this threshold (3 ms) bypass sub-frame pacing.
pub const LAN_RTT_THRESHOLD_US: u64 = 3_000;
/// Conservative shallow Quinn outgoing datagram queue gate on degraded/congested WAN (~8 × 1200 B).
pub const DEFAULT_WAN_QUINN_QUEUE_CAP: usize = 8 * 1_200;
/// Quinn outgoing datagram queue gate on a clean, uncongested WAN path (~12 × 1200 B).
pub const CLEAN_WAN_QUINN_QUEUE_CAP: usize = 12 * 1_200;
/// Default Quinn outgoing datagram queue gate on LAN (allows full high-bitrate frames without
/// throttling Gigabit/loopback links while still bounding worst-case queue depth).
pub const DEFAULT_LAN_QUINN_QUEUE_CAP: usize = 256 * 1_024;
/// Portion of a frame interval over which a degraded/congested WAN video frame is paced (60%).
pub const SPREAD_PERCENT: u64 = 60;
/// Minimum degraded/congested WAN pacing spread per frame (2 ms).
pub const MIN_SPREAD_US: u64 = 2_000;
/// Maximum degraded/congested WAN pacing spread per frame (12 ms).
pub const MAX_SPREAD_US: u64 = 12_000;
/// Portion of a frame interval over which a clean WAN video frame is paced (42%).
pub const CLEAN_SPREAD_PERCENT: u64 = 42;
/// Minimum clean WAN pacing spread per frame (2 ms).
pub const CLEAN_MIN_SPREAD_US: u64 = 2_000;
/// Maximum clean WAN pacing spread per frame (7 ms).
pub const CLEAN_MAX_SPREAD_US: u64 = 7_000;
/// Micro-batch size bounds for paced video sends.
pub const MIN_BURST_PACKETS: usize = 2;
pub const MAX_BURST_PACKETS: usize = 4;
/// Upper micro-batch bound on a clean WAN path.
pub const MAX_CLEAN_BURST_PACKETS: usize = 4;
/// Queuing delay threshold (µs) at or above which WAN pacing switches to the conservative profile.
pub const CONGESTED_QDELAY_US: u64 = 8_000;
/// Packet loss threshold (ppm, `1_000` = 0.1%) at or above which conservative pacing engages.
pub const CONGESTED_LOSS_PPM: u32 = 1_000;
/// FEC repair rate threshold (ppm, `5_000` = 0.5%) at or above which conservative pacing engages.
pub const CONGESTED_REPAIR_PPM: u32 = 5_000;

const MIN_DRAIN_WAIT_US: u64 = 200;
const MAX_DRAIN_WAIT_US: u64 = 2_000;
const DEFAULT_DRAIN_WAIT_US: u64 = 500;

/// Live WAN link-health metrics used by [`DatagramPacer`] to choose between clean-WAN
/// pacing (42% spread, 2–7 ms) and conservative congestion-spreading (60% spread, 2–12 ms).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PacerLinkHealth {
    pub queuing_delay_us: u64,
    pub loss_ppm: u32,
    pub repair_ppm: u32,
}

impl PacerLinkHealth {
    /// True when queuing delay, loss, and FEC repair activity are all below congestion thresholds.
    pub fn is_clean(&self) -> bool {
        self.queuing_delay_us < CONGESTED_QDELAY_US
            && self.loss_ppm < CONGESTED_LOSS_PPM
            && self.repair_ppm < CONGESTED_REPAIR_PPM
    }
}

/// Compute the active WAN sub-frame pacing spread in microseconds for a given stream refresh rate
/// and link health (`clean == true`: 42% clamped to `2_000..=7_000 µs`; degraded/congested: 60%
/// clamped to `2_000..=12_000 µs`).
pub fn wan_frame_spread_us(refresh_hz: u32, clean: bool) -> u64 {
    let frame_interval_us = 1_000_000u64 / refresh_hz.max(1) as u64;
    if clean {
        (frame_interval_us * CLEAN_SPREAD_PERCENT / 100)
            .clamp(CLEAN_MIN_SPREAD_US, CLEAN_MAX_SPREAD_US)
    } else {
        (frame_interval_us * SPREAD_PERCENT / 100).clamp(MIN_SPREAD_US, MAX_SPREAD_US)
    }
}

/// Priority lane for outgoing QUIC datagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// Latency-critical datagrams (audio, cursor, rumble, control/input). Always preempts video
    /// with zero pacing delay.
    Urgent,
    /// Video fragments and interleaved FEC parity for the current frame.
    Video,
}

/// Next step returned by [`DatagramPacer::poll_next`].
#[derive(Debug, PartialEq, Eq)]
pub enum PaceAction {
    /// Hand this datagram to QUIC right now.
    Send(Vec<u8>),
    /// Wait this exact duration before polling again (next micro-batch deadline or queue drain).
    Wait(Duration),
    /// Both lanes are empty; park until new packets arrive.
    Idle,
}

/// Recommended FEC parity interleaving and redundancy parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FecPolicy {
    /// Interleaving stride across data fragments (`1` = contiguous groups, `4` = survives 4-packet
    /// consecutive burst losses).
    pub stride: u8,
    /// Number of data fragments covered by each XOR parity datagram.
    pub group_size: usize,
}

impl Default for FecPolicy {
    fn default() -> Self {
        Self { stride: 1, group_size: 10 }
    }
}

impl FecPolicy {
    /// Approximate parity bandwidth overhead as a percentage (`100 / group_size`).
    pub fn overhead_percent(&self) -> f32 {
        if self.group_size == 0 {
            return 0.0;
        }
        100.0 / self.group_size as f32
    }
}

/// Recommend FEC stride and group size from path RTT and recent loss/repair rates (in parts per
/// million, where `10_000` ppm = 1.0%).
pub fn recommend_fec(
    min_rtt_us: u64,
    loss_rate_ppm: u32,
    repair_rate_ppm: u32,
    gaming: bool,
) -> FecPolicy {
    // Heavy loss (> 1.5% loss, or > 1.0% in gaming mode, or > 4.0% FEC repairs): 20% parity.
    let heavy_loss = loss_rate_ppm > 15_000
        || (gaming && loss_rate_ppm > 10_000)
        || repair_rate_ppm > 40_000;
    if heavy_loss {
        return FecPolicy { stride: 4, group_size: 5 };
    }

    // Moderate loss (> 0.3% loss or > 1.0% repairs; gaming steps up proactively at > 0.15% / > 0.5%).
    let moderate_loss = loss_rate_ppm > 3_000
        || repair_rate_ppm > 10_000
        || (gaming && (loss_rate_ppm > 1_500 || repair_rate_ppm > 5_000));
    if moderate_loss {
        return FecPolicy { stride: 4, group_size: 6 };
    }

    // Clean LAN (< 3 ms RTT): contiguous groups, 10% overhead, minimal reassembly latency.
    if min_rtt_us < LAN_RTT_THRESHOLD_US {
        if loss_rate_ppm > 1_000 || repair_rate_ppm > 5_000 {
            return FecPolicy { stride: 2, group_size: 8 };
        }
        return FecPolicy { stride: 1, group_size: 10 };
    }

    // Clean WAN (>= 3 ms RTT): 4-way interleaving (~10% overhead) survives 4-packet ISP/Wi-Fi bursts.
    FecPolicy { stride: 4, group_size: 10 }
}

struct QueuedFrame {
    packets: VecDeque<Vec<u8>>,
    enqueued_at: Instant,
    started_at: Option<Instant>,
    spread: Duration,
    burst_size: usize,
    total_batches: usize,
    batch_index: usize,
    sent_in_batch: usize,
}

impl QueuedFrame {
    fn new(packets: VecDeque<Vec<u8>>, enqueued_at: Instant, spread: Duration, burst_size: usize) -> Self {
        let count = packets.len();
        let burst_size = burst_size.clamp(MIN_BURST_PACKETS, MAX_CLEAN_BURST_PACKETS);
        let total_batches = count.div_ceil(burst_size).max(1);
        Self {
            packets,
            enqueued_at,
            started_at: None,
            spread,
            burst_size,
            total_batches,
            batch_index: 0,
            sent_in_batch: 0,
        }
    }

    fn effective_spread(&self, started_at: Instant) -> Duration {
        let waited = started_at.saturating_duration_since(self.enqueued_at);
        self.spread.saturating_sub(waited)
    }

    fn batch_deadline(&mut self, now: Instant) -> Instant {
        let started = *self.started_at.get_or_insert(now);
        if self.total_batches <= 1 || self.batch_index == 0 {
            return started;
        }
        let spread = self.effective_spread(started);
        if spread.is_zero() {
            return started;
        }
        let intervals = (self.total_batches - 1) as u128;
        let idx = (self.batch_index as u128).min(intervals);
        let offset_ns = (spread.as_nanos() * idx / intervals) as u64;
        started + Duration::from_nanos(offset_ns)
    }

    fn batch_interval(&self) -> Duration {
        if self.total_batches <= 1 {
            return Duration::ZERO;
        }
        let intervals = (self.total_batches - 1) as u128;
        Duration::from_nanos((self.spread.as_nanos() / intervals) as u64)
    }
}

/// Prioritized sub-frame datagram pacer.
pub struct DatagramPacer {
    urgent: VecDeque<Vec<u8>>,
    urgent_capacity: usize,
    urgent_dropped: u64,
    video: VecDeque<QueuedFrame>,
    video_packets: usize,
    video_bytes: usize,
    refresh_hz: u32,
    min_rtt_us: Option<u64>,
    link_health: PacerLinkHealth,
    max_quinn_override: Option<usize>,
    burst_override: Option<usize>,
    target_bps: u32,
    last_frame_dwell_us: u64,
    avg_dwell_us: u64,
    dwell_samples: u64,
}

impl DatagramPacer {
    /// Create a pacer configured for `refresh_hz` frames per second (e.g. 60, 120, 144).
    pub fn new(refresh_hz: u32) -> Self {
        Self {
            urgent: VecDeque::with_capacity(URGENT_CAPACITY),
            urgent_capacity: URGENT_CAPACITY,
            urgent_dropped: 0,
            video: VecDeque::with_capacity(4),
            video_packets: 0,
            video_bytes: 0,
            refresh_hz: refresh_hz.max(1),
            min_rtt_us: None,
            link_health: PacerLinkHealth::default(),
            max_quinn_override: None,
            burst_override: None,
            target_bps: 0,
            last_frame_dwell_us: 0,
            avg_dwell_us: 0,
            dwell_samples: 0,
        }
    }

    /// Update the stream refresh rate used to compute the sub-frame pacing spread.
    pub fn set_refresh_hz(&mut self, refresh_hz: u32) {
        self.refresh_hz = refresh_hz.max(1);
    }

    /// Update the observed minimum path RTT in microseconds. Values below [`LAN_RTT_THRESHOLD_US`]
    /// enable zero-latency LAN bypass while keeping [`Lane::Urgent`] preemption active.
    pub fn set_min_rtt_us(&mut self, min_rtt_us: u64) {
        self.min_rtt_us = Some(min_rtt_us);
    }

    /// Update observed WAN link health (queuing delay in microseconds, loss and FEC repair rates
    /// in parts per million) to switch smoothly between clean-WAN tight pacing and conservative
    /// congestion spreading.
    pub fn set_link_health(&mut self, queuing_delay_us: u64, loss_ppm: u32, repair_ppm: u32) {
        self.link_health = PacerLinkHealth { queuing_delay_us, loss_ppm, repair_ppm };
    }

    /// Latest link-health metrics applied to this pacer.
    pub fn link_health(&self) -> PacerLinkHealth {
        self.link_health
    }

    /// Whether sub-frame pacing is currently bypassed for a low-latency LAN path.
    pub fn is_lan_bypass(&self) -> bool {
        self.min_rtt_us.is_some_and(|rtt| rtt < LAN_RTT_THRESHOLD_US)
    }

    /// Whether the pacer is currently using the tight clean-WAN profile (non-LAN path with no
    /// observed queuing congestion, loss, or elevated FEC repair activity).
    pub fn is_clean_wan(&self) -> bool {
        !self.is_lan_bypass() && self.link_health.is_clean()
    }

    /// Explicitly set the maximum Quinn outgoing datagram queue depth before pacing pauses video.
    pub fn set_max_quinn_queued_bytes(&mut self, max_bytes: usize) {
        self.max_quinn_override = Some(max_bytes);
    }

    /// Effective Quinn outgoing datagram queue gate in bytes.
    pub fn max_quinn_queued_bytes(&self) -> usize {
        if let Some(cap) = self.max_quinn_override {
            return cap;
        }
        if self.is_lan_bypass() {
            DEFAULT_LAN_QUINN_QUEUE_CAP
        } else if self.link_health.is_clean() {
            CLEAN_WAN_QUINN_QUEUE_CAP
        } else {
            DEFAULT_WAN_QUINN_QUEUE_CAP
        }
    }

    /// Optional hint of the active encoder target bitrate (bits/sec) to refine Quinn queue drain
    /// wait estimates when backpressured.
    pub fn set_target_bps(&mut self, bps: u32) {
        self.target_bps = bps;
    }

    /// Override the micro-batch packet count (clamped to `2..=4`).
    pub fn set_burst_packets(&mut self, burst: usize) {
        self.burst_override = Some(burst.clamp(MIN_BURST_PACKETS, MAX_CLEAN_BURST_PACKETS));
    }

    /// Current sub-frame pacing spread (`Duration::ZERO` on LAN bypass; 42% clamped to
    /// 2–7 ms on clean WAN; 60% clamped to 2–12 ms on degraded/congested WAN).
    pub fn frame_spread(&self) -> Duration {
        if self.is_lan_bypass() {
            return Duration::ZERO;
        }
        Duration::from_micros(wan_frame_spread_us(self.refresh_hz, self.link_health.is_clean()))
    }

    /// Estimated active sub-frame pacing spread in microseconds for host Vsync lead-time
    /// alignment (`0` on LAN bypass).
    pub fn estimated_frame_spread_us(&self) -> u64 {
        self.frame_spread().as_micros() as u64
    }

    /// Enqueue a single datagram onto `lane`.
    pub fn enqueue(&mut self, lane: Lane, packet: Vec<u8>, now: Instant) {
        match lane {
            Lane::Urgent => self.enqueue_urgent(packet),
            Lane::Video => self.enqueue_video_frame(std::iter::once(packet), now),
        }
    }

    /// Enqueue a latency-critical datagram (audio, cursor, rumble, control/input). Drops the oldest
    /// queued urgent packet if the bounded ring is full.
    pub fn enqueue_urgent(&mut self, packet: Vec<u8>) {
        if self.urgent.len() >= self.urgent_capacity {
            self.urgent.pop_front();
            self.urgent_dropped = self.urgent_dropped.saturating_add(1);
        }
        self.urgent.push_back(packet);
    }

    /// Enqueue all fragments (and interleaved parity datagrams) of one video frame.
    pub fn enqueue_video_frame<I>(&mut self, packets: I, now: Instant)
    where
        I: IntoIterator<Item = Vec<u8>>,
    {
        let mut queue = VecDeque::new();
        let mut bytes = 0usize;
        for pkt in packets {
            bytes = bytes.saturating_add(pkt.len());
            queue.push_back(pkt);
        }
        if queue.is_empty() {
            return;
        }
        let count = queue.len();
        let clean = self.link_health.is_clean();
        let burst = self.burst_override.unwrap_or_else(|| auto_burst_size(count, clean));
        let spread = self.frame_spread();
        self.video_packets = self.video_packets.saturating_add(count);
        self.video_bytes = self.video_bytes.saturating_add(bytes);
        self.video.push_back(QueuedFrame::new(queue, now, spread, burst));
    }

    /// Determine the next pacing action given current time `now` and Quinn's currently queued
    /// outgoing datagram bytes.
    pub fn poll_next(&mut self, now: Instant, quinn_queued_bytes: usize) -> PaceAction {
        // Urgent lane always preempts video with zero pacing delay.
        if let Some(pkt) = self.urgent.pop_front() {
            return PaceAction::Send(pkt);
        }

        let lan_bypass = self.is_lan_bypass();
        let quinn_cap = self.max_quinn_queued_bytes();
        let target_bps = self.target_bps;

        let Some(frame) = self.video.front_mut() else {
            return PaceAction::Idle;
        };

        // Gate video sends on Quinn's outgoing datagram queue depth so video never starves
        // reliable streams or swells Quinn's internal FIFO.
        if quinn_queued_bytes >= quinn_cap {
            let next_len = frame.packets.front().map_or(1_200, Vec::len);
            let fallback = frame.batch_interval();
            let wait = compute_drain_wait(quinn_queued_bytes, quinn_cap, next_len, target_bps, fallback);
            return PaceAction::Wait(wait);
        }

        if !lan_bypass {
            let deadline = frame.batch_deadline(now);
            if now < deadline {
                return PaceAction::Wait(deadline.saturating_duration_since(now));
            }
        }

        let pkt = frame.packets.pop_front().expect("queued frame is non-empty");
        self.video_packets = self.video_packets.saturating_sub(1);
        self.video_bytes = self.video_bytes.saturating_sub(pkt.len());
        frame.sent_in_batch += 1;
        if frame.sent_in_batch >= frame.burst_size {
            frame.sent_in_batch = 0;
            frame.batch_index += 1;
        }

        if frame.packets.is_empty() {
            let dwell_us = now.saturating_duration_since(frame.enqueued_at).as_micros() as u64;
            self.video.pop_front();
            self.record_dwell(dwell_us);
        }

        PaceAction::Send(pkt)
    }

    /// Discard all queued video frames (e.g. on stream epoch restart) while preserving urgent packets.
    pub fn clear_video(&mut self) {
        self.video.clear();
        self.video_packets = 0;
        self.video_bytes = 0;
    }

    /// Drops the front queued video frame if it has dwelled in the pacer for at least
    /// `max_dwell` without completing, preventing a stalled frame from head-of-line blocking
    /// the encoder pipeline. Returns `true` if a frame was dropped.
    pub fn drop_stale_video(&mut self, now: Instant, max_dwell: Duration) -> bool {
        let Some(front) = self.video.front() else {
            return false;
        };
        let dwell = now.saturating_duration_since(front.enqueued_at);
        if dwell < max_dwell {
            return false;
        }
        let dropped = self.video.pop_front().expect("checked front");
        let dropped_bytes: usize = dropped.packets.iter().map(Vec::len).sum();
        self.video_packets = self.video_packets.saturating_sub(dropped.packets.len());
        self.video_bytes = self.video_bytes.saturating_sub(dropped_bytes);
        self.record_dwell(dwell.as_micros() as u64);
        true
    }

    /// Time in microseconds from enqueueing the last completed video frame until its final fragment
    /// left the pacer.
    pub fn last_frame_dwell_us(&self) -> u64 {
        self.last_frame_dwell_us
    }

    /// EWMA-smoothed video frame dwell time in microseconds for [`crate::rate::RateController`].
    pub fn avg_dwell_us(&self) -> u64 {
        self.avg_dwell_us
    }

    /// Live dwell time of the oldest queued video frame, or `0` if the video lane is empty.
    pub fn current_dwell_us(&self, now: Instant) -> u64 {
        self.video
            .front()
            .map_or(0, |f| now.saturating_duration_since(f.enqueued_at).as_micros() as u64)
    }

    pub fn urgent_len(&self) -> usize {
        self.urgent.len()
    }

    pub fn urgent_dropped(&self) -> u64 {
        self.urgent_dropped
    }

    pub fn video_frames_queued(&self) -> usize {
        self.video.len()
    }

    pub fn video_packets_queued(&self) -> usize {
        self.video_packets
    }

    pub fn video_bytes_queued(&self) -> usize {
        self.video_bytes
    }

    fn record_dwell(&mut self, dwell_us: u64) {
        self.last_frame_dwell_us = dwell_us;
        if self.dwell_samples == 0 {
            self.avg_dwell_us = dwell_us;
        } else {
            // Alpha = 0.25 EWMA with rounding.
            self.avg_dwell_us = (self.avg_dwell_us.saturating_mul(3).saturating_add(dwell_us) + 2) / 4;
        }
        self.dwell_samples = self.dwell_samples.saturating_add(1);
    }
}

fn auto_burst_size(packet_count: usize, clean: bool) -> usize {
    if clean {
        if packet_count <= 24 {
            2
        } else if packet_count <= 64 {
            3
        } else {
            MAX_CLEAN_BURST_PACKETS
        }
    } else if packet_count <= 24 {
        2
    } else if packet_count <= 96 {
        3
    } else {
        MAX_BURST_PACKETS
    }
}

fn compute_drain_wait(
    quinn_queued_bytes: usize,
    quinn_cap: usize,
    next_pkt_len: usize,
    target_bps: u32,
    batch_interval: Duration,
) -> Duration {
    if target_bps > 0 {
        let excess_bytes = quinn_queued_bytes.saturating_sub(quinn_cap).saturating_add(next_pkt_len.max(1));
        let drain_us = (excess_bytes as u128 * 8 * 1_000_000 / target_bps as u128) as u64;
        return Duration::from_micros(drain_us.clamp(MIN_DRAIN_WAIT_US, MAX_DRAIN_WAIT_US));
    }
    let fallback_us = batch_interval.as_micros() as u64;
    if fallback_us > 0 {
        Duration::from_micros(fallback_us.clamp(MIN_DRAIN_WAIT_US, MAX_DRAIN_WAIT_US))
    } else {
        Duration::from_micros(DEFAULT_DRAIN_WAIT_US)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_frame(count: usize, size: usize) -> Vec<Vec<u8>> {
        (0..count)
            .map(|i| {
                let mut v = vec![0xAA; size];
                if size >= 2 {
                    v[0] = (i & 0xFF) as u8;
                    v[1] = ((i >> 8) & 0xFF) as u8;
                }
                v
            })
            .collect()
    }

    #[test]
    fn urgent_preempts_200_packet_video_frame_immediately() {
        let mut pacer = DatagramPacer::new(60);
        pacer.set_min_rtt_us(30_000);
        let t0 = Instant::now();
        pacer.enqueue_video_frame(make_frame(200, 1_100), t0);

        // Send first packet of video frame.
        match pacer.poll_next(t0, 0) {
            PaceAction::Send(p) => assert_eq!(p.len(), 1_100),
            other => panic!("expected first video packet, got {other:?}"),
        }

        // Enqueue urgent audio and cursor packets while 199 video packets remain.
        pacer.enqueue(Lane::Urgent, vec![0x01; 64], t0);
        pacer.enqueue(Lane::Urgent, vec![0x02; 24], t0);

        // Urgent packets pop immediately ahead of remaining video — even if Quinn queue is above
        // the video cap or between video micro-batch deadlines.
        let over_cap = pacer.max_quinn_queued_bytes() + 4_000;
        assert_eq!(pacer.poll_next(t0, over_cap), PaceAction::Send(vec![0x01; 64]));
        assert_eq!(pacer.poll_next(t0, over_cap), PaceAction::Send(vec![0x02; 24]));

        // Video remains queued and gated when Quinn queue is full.
        assert_eq!(pacer.video_packets_queued(), 199);
        assert!(matches!(pacer.poll_next(t0, over_cap), PaceAction::Wait(_)));
    }

    #[test]
    fn clean_wan_pacing_uses_42_percent_spread_and_switches_on_congestion() {
        let mut pacer = DatagramPacer::new(60);
        pacer.set_min_rtt_us(32_000);
        assert!(!pacer.is_lan_bypass());
        assert!(pacer.is_clean_wan());
        assert_eq!(pacer.max_quinn_queued_bytes(), CLEAN_WAN_QUINN_QUEUE_CAP);

        // 60 Hz => 16_666 us interval => 42% = 6_999 us (~7.0 ms, clamped 2-7 ms).
        let expected_spread = pacer.frame_spread();
        assert_eq!(expected_spread.as_micros() as u64, 6_999);
        assert_eq!(pacer.estimated_frame_spread_us(), 6_999);

        // Verify clean vs degraded clamps across 30/60/120/240 Hz.
        assert_eq!(wan_frame_spread_us(30, true), CLEAN_MAX_SPREAD_US);
        assert_eq!(wan_frame_spread_us(60, true), 6_999);
        assert_eq!(wan_frame_spread_us(120, true), 3_499);
        assert_eq!(wan_frame_spread_us(240, true), CLEAN_MIN_SPREAD_US);
        assert_eq!(wan_frame_spread_us(30, false), MAX_SPREAD_US);
        assert_eq!(wan_frame_spread_us(60, false), 9_999);
        assert_eq!(wan_frame_spread_us(120, false), 4_999);
        assert_eq!(wan_frame_spread_us(240, false), 2_499);

        let t0 = Instant::now();
        pacer.enqueue_video_frame(make_frame(200, 1_100), t0);

        let mut now = t0;
        let mut send_times_us = Vec::with_capacity(200);
        let mut max_burst_at_same_instant = 0usize;
        let mut current_burst = 0usize;
        let mut last_send = None;

        loop {
            match pacer.poll_next(now, 0) {
                PaceAction::Send(_) => {
                    if last_send == Some(now) {
                        current_burst += 1;
                    } else {
                        current_burst = 1;
                        last_send = Some(now);
                    }
                    max_burst_at_same_instant = max_burst_at_same_instant.max(current_burst);
                    send_times_us.push(now.duration_since(t0).as_micros() as u64);
                }
                PaceAction::Wait(d) => {
                    assert!(!d.is_zero(), "wait duration must be non-zero");
                    now += d;
                }
                PaceAction::Idle => break,
            }
        }

        assert_eq!(send_times_us.len(), 200);
        assert!(
            max_burst_at_same_instant <= MAX_CLEAN_BURST_PACKETS,
            "clean WAN burst {max_burst_at_same_instant} exceeded {MAX_CLEAN_BURST_PACKETS}"
        );
        assert_eq!(send_times_us[0], 0);
        let total_us = *send_times_us.last().unwrap();
        assert!(
            total_us.abs_diff(expected_spread.as_micros() as u64) <= 50,
            "clean WAN pacing spread {total_us} us differed from expected {} us",
            expected_spread.as_micros()
        );
        let mid_us = send_times_us[100];
        assert!(
            (3_100..=3_900).contains(&mid_us),
            "clean WAN midpoint packet sent at {mid_us} us, expected ~3500 us"
        );

        // Threshold boundaries: each individual degradation signal triggers conservative profile.
        pacer.set_link_health(CONGESTED_QDELAY_US - 1, CONGESTED_LOSS_PPM - 1, CONGESTED_REPAIR_PPM - 1);
        assert!(pacer.is_clean_wan());
        assert_eq!(pacer.max_quinn_queued_bytes(), CLEAN_WAN_QUINN_QUEUE_CAP);
        assert_eq!(pacer.estimated_frame_spread_us(), 6_999);

        pacer.set_link_health(CONGESTED_QDELAY_US, 0, 0);
        assert!(!pacer.is_clean_wan());
        assert_eq!(pacer.max_quinn_queued_bytes(), DEFAULT_WAN_QUINN_QUEUE_CAP);
        assert_eq!(pacer.estimated_frame_spread_us(), 9_999);

        pacer.set_link_health(0, CONGESTED_LOSS_PPM, 0);
        assert!(!pacer.is_clean_wan());
        assert_eq!(pacer.max_quinn_queued_bytes(), DEFAULT_WAN_QUINN_QUEUE_CAP);

        pacer.set_link_health(0, 0, CONGESTED_REPAIR_PPM);
        assert!(!pacer.is_clean_wan());
        assert_eq!(pacer.estimated_frame_spread_us(), 9_999);

        // Recovery back to clean restores 42% spread and 14.4 KiB queue cap.
        pacer.set_link_health(500, 0, 0);
        assert!(pacer.is_clean_wan());
        assert_eq!(pacer.max_quinn_queued_bytes(), CLEAN_WAN_QUINN_QUEUE_CAP);
        assert_eq!(pacer.estimated_frame_spread_us(), 6_999);

        // LAN bypass stays 0 us / LAN queue cap even when link health looks degraded.
        pacer.set_link_health(20_000, 10_000, 20_000);
        pacer.set_min_rtt_us(1_500);
        assert!(pacer.is_lan_bypass());
        assert_eq!(pacer.estimated_frame_spread_us(), 0);
        assert_eq!(pacer.max_quinn_queued_bytes(), DEFAULT_LAN_QUINN_QUEUE_CAP);
    }

    #[test]
    fn degraded_wan_sub_frame_pacing_spreads_200_packets_across_60_percent_of_frame_interval() {
        let mut pacer = DatagramPacer::new(60);
        pacer.set_min_rtt_us(30_000);
        pacer.set_link_health(10_000, 0, 0);
        assert!(!pacer.is_lan_bypass());
        assert!(!pacer.is_clean_wan());
        assert_eq!(pacer.max_quinn_queued_bytes(), DEFAULT_WAN_QUINN_QUEUE_CAP);
        // 60 Hz => 16_666 us interval => 60% = 9_999 us (~10 ms).
        let expected_spread = pacer.frame_spread();
        assert!((9_900..=10_100).contains(&expected_spread.as_micros()));

        let t0 = Instant::now();
        pacer.enqueue_video_frame(make_frame(200, 1_100), t0);

        let mut now = t0;
        let mut send_times_us = Vec::with_capacity(200);
        let mut max_burst_at_same_instant = 0usize;
        let mut current_burst = 0usize;
        let mut last_send = None;

        loop {
            match pacer.poll_next(now, 0) {
                PaceAction::Send(_) => {
                    if last_send == Some(now) {
                        current_burst += 1;
                    } else {
                        current_burst = 1;
                        last_send = Some(now);
                    }
                    max_burst_at_same_instant = max_burst_at_same_instant.max(current_burst);
                    send_times_us.push(now.duration_since(t0).as_micros() as u64);
                }
                PaceAction::Wait(d) => {
                    assert!(!d.is_zero(), "wait duration must be non-zero");
                    now += d;
                }
                PaceAction::Idle => break,
            }
        }

        assert_eq!(send_times_us.len(), 200);
        assert!(
            max_burst_at_same_instant <= MAX_BURST_PACKETS,
            "burst {max_burst_at_same_instant} exceeded micro-batch limit {MAX_BURST_PACKETS}"
        );
        // First micro-batch sent immediately at t = 0.
        assert_eq!(send_times_us[0], 0);
        // Last packet leaves right at the 60% frame spread (~10 ms).
        let total_us = *send_times_us.last().unwrap();
        assert!(
            total_us.abs_diff(expected_spread.as_micros() as u64) <= 50,
            "total pacing spread {total_us} us differed from expected {} us",
            expected_spread.as_micros()
        );
        // Midpoint packet (~100th) leaves near half the spread (~5 ms), confirming even spacing.
        let mid_us = send_times_us[100];
        assert!(
            (4_500..=5_500).contains(&mid_us),
            "midpoint packet sent at {mid_us} us, expected ~5000 us"
        );
        assert_eq!(pacer.last_frame_dwell_us(), total_us);
        assert_eq!(pacer.avg_dwell_us(), total_us);
    }

    #[test]
    fn lan_auto_bypass_has_zero_pacing_delay_and_keeps_urgent_preemption() {
        let mut pacer = DatagramPacer::new(60);
        pacer.set_min_rtt_us(1_000);
        assert!(pacer.is_lan_bypass());
        assert_eq!(pacer.frame_spread(), Duration::ZERO);

        let t0 = Instant::now();
        pacer.enqueue_video_frame(make_frame(200, 1_100), t0);

        // Send 50 video packets with zero waits, then inject an urgent packet.
        for _ in 0..50 {
            assert!(matches!(pacer.poll_next(t0, 0), PaceAction::Send(_)));
        }
        pacer.enqueue_urgent(vec![0x99; 40]);
        assert_eq!(pacer.poll_next(t0, 0), PaceAction::Send(vec![0x99; 40]));

        // Remaining 150 video packets drain immediately at t0 with zero waits.
        for _ in 0..150 {
            assert!(matches!(pacer.poll_next(t0, 0), PaceAction::Send(_)));
        }
        assert_eq!(pacer.poll_next(t0, 0), PaceAction::Idle);
        assert_eq!(pacer.last_frame_dwell_us(), 0);
    }

    #[test]
    fn quinn_queue_cap_prevents_overflow_and_tracks_live_dwell() {
        // Clean WAN profile: 12 x 1200 B = 14_400 B queue cap.
        let mut clean_pacer = DatagramPacer::new(60);
        clean_pacer.set_min_rtt_us(25_000);
        clean_pacer.set_target_bps(25_000_000);
        assert_eq!(clean_pacer.max_quinn_queued_bytes(), CLEAN_WAN_QUINN_QUEUE_CAP);

        let t0 = Instant::now();
        clean_pacer.enqueue_video_frame(make_frame(24, 1_200), t0);
        let mut clean_queued = 0usize;
        let mut clean_sent = 0usize;
        let mut now = t0;
        for _ in 0..48 {
            match clean_pacer.poll_next(now, clean_queued) {
                PaceAction::Send(pkt) => {
                    clean_queued += pkt.len();
                    clean_sent += 1;
                }
                PaceAction::Wait(d) => {
                    if clean_queued >= CLEAN_WAN_QUINN_QUEUE_CAP {
                        break;
                    }
                    now += d;
                }
                PaceAction::Idle => break,
            }
        }
        assert_eq!(clean_sent, 12);
        assert_eq!(clean_queued, CLEAN_WAN_QUINN_QUEUE_CAP);

        // Degraded WAN profile: falls back to shallow 8 x 1200 B = 9_600 B queue cap.
        let mut pacer = DatagramPacer::new(60);
        pacer.set_min_rtt_us(25_000);
        pacer.set_link_health(12_000, 0, 0);
        pacer.set_target_bps(20_000_000);
        assert_eq!(pacer.max_quinn_queued_bytes(), DEFAULT_WAN_QUINN_QUEUE_CAP);

        pacer.enqueue_video_frame(make_frame(20, 1_200), t0);

        // Simulate Quinn's queue filling up as we send: cap = 9_600 B (8 packets).
        let mut simulated_quinn_bytes = 0usize;
        let mut sent = 0usize;
        let mut now = t0;
        for _ in 0..32 {
            match pacer.poll_next(now, simulated_quinn_bytes) {
                PaceAction::Send(pkt) => {
                    simulated_quinn_bytes += pkt.len();
                    sent += 1;
                }
                PaceAction::Wait(d) => {
                    if simulated_quinn_bytes >= DEFAULT_WAN_QUINN_QUEUE_CAP {
                        break;
                    }
                    now += d;
                }
                PaceAction::Idle => break,
            }
        }

        // Must stop once Quinn's queue reaches 9_600 B (never exceeding cap before gating).
        assert_eq!(sent, 8);
        assert_eq!(simulated_quinn_bytes, DEFAULT_WAN_QUINN_QUEUE_CAP);

        // Polling again while stalled returns Wait and live dwell reflects the stall.
        let stall_time = now + Duration::from_millis(18);
        assert!(matches!(pacer.poll_next(stall_time, simulated_quinn_bytes), PaceAction::Wait(_)));
        assert!(pacer.current_dwell_us(stall_time) >= 18_000);

        // Once Quinn drains below cap, video resumes immediately.
        assert!(matches!(pacer.poll_next(stall_time, 0), PaceAction::Send(_)));
    }

    #[test]
    fn urgent_lane_is_bounded_drop_oldest() {
        let mut pacer = DatagramPacer::new(60);
        for i in 0..(URGENT_CAPACITY + 5) {
            pacer.enqueue_urgent(vec![i as u8]);
        }
        assert_eq!(pacer.urgent_len(), URGENT_CAPACITY);
        assert_eq!(pacer.urgent_dropped(), 5);
        // Oldest 5 (0..5) were dropped; first popped is 5.
        assert_eq!(pacer.poll_next(Instant::now(), 0), PaceAction::Send(vec![5]));
    }

    #[test]
    fn adaptive_fec_thresholds_match_lan_and_wan_regimes() {
        // Clean LAN (< 3 ms, 0 loss).
        assert_eq!(recommend_fec(1_000, 0, 0, false), FecPolicy { stride: 1, group_size: 10 });
        assert_eq!(recommend_fec(2_500, 0, 0, true), FecPolicy { stride: 1, group_size: 10 });

        // Clean WAN (>= 3 ms, 0 loss): 4-way interleaving, ~10% overhead.
        assert_eq!(recommend_fec(3_000, 0, 0, false), FecPolicy { stride: 4, group_size: 10 });
        assert_eq!(recommend_fec(35_000, 1_000, 2_000, false), FecPolicy { stride: 4, group_size: 10 });

        // Lossy WAN (> 0.3% loss or > 1.0% FEC repairs): ~16.7% overhead.
        assert_eq!(recommend_fec(35_000, 3_500, 0, false), FecPolicy { stride: 4, group_size: 6 });
        assert_eq!(recommend_fec(35_000, 0, 12_000, false), FecPolicy { stride: 4, group_size: 6 });
        // Gaming steps up proactively on lighter loss (> 0.15%).
        assert_eq!(recommend_fec(35_000, 2_000, 0, true), FecPolicy { stride: 4, group_size: 6 });

        // Heavy loss (> 1.5%): 20% overhead.
        assert_eq!(recommend_fec(35_000, 16_000, 0, false), FecPolicy { stride: 4, group_size: 5 });
        assert_eq!(recommend_fec(35_000, 12_000, 0, true), FecPolicy { stride: 4, group_size: 5 });
    }

    #[test]
    fn drop_stale_video_evicts_stalled_frame_and_preserves_urgent() {
        let mut pacer = DatagramPacer::new(60);
        pacer.set_min_rtt_us(10_000);
        let t0 = Instant::now();
        pacer.enqueue_video_frame(make_frame(200, 1_100), t0);
        pacer.enqueue_urgent(vec![0x99; 32]);

        let limit = Duration::from_millis(150);
        assert!(!pacer.drop_stale_video(t0 + Duration::from_millis(149), limit));
        assert_eq!(pacer.video_frames_queued(), 1);
        assert_eq!(pacer.video_packets_queued(), 200);
        assert_eq!(pacer.video_bytes_queued(), 220_000);
        assert_eq!(pacer.urgent_len(), 1);

        assert!(pacer.drop_stale_video(t0 + limit, limit));
        assert_eq!(pacer.video_frames_queued(), 0);
        assert_eq!(pacer.video_packets_queued(), 0);
        assert_eq!(pacer.video_bytes_queued(), 0);
        assert_eq!(pacer.last_frame_dwell_us(), 150_000);
        assert_eq!(pacer.urgent_len(), 1);
        assert_eq!(pacer.poll_next(t0 + limit, 0), PaceAction::Send(vec![0x99; 32]));
    }
}
