//! Low-latency WAN game-streaming congestion controller for Quinn.
//!
//! Quinn's built-in experimental `BbrConfig` has several defects for real-time WAN game streaming:
//! - Quinn's `Pacer` ignores `ControllerMetrics::pacing_rate` and always paces at `1.25 * cwnd / rtt`
//!   (which becomes `>= 2.5x` bottleneck bandwidth when BBR sets `cwnd_gain = 2.0`).
//! - `BandwidthEstimation` only updates its max filter when a new sample exceeds the old maximum, so
//!   peaks never expire when available bandwidth drops mid-session.
//! - Startup compares `cwnd_gain` against `target_window` (allowing unbounded growth), starts at
//!   240 KiB, triggers 200 ms `ProbeRtt` stalls every 10 s, and ignores ECN CE notifications.
//!
//! [`GamingCc`] replaces BBR with a delay-aware, loss-tolerant, ECN-responsive controller tailored
//! for Quinn's `1.25 * cwnd / rtt` pacer:
//! - **Decaying sliding-window bandwidth estimator** over 10 RTT rounds or 2 s so mid-session
//!   bandwidth drops expire cleanly without retaining stale peaks.
//! - **30 s sliding-window `min_rtt` tracker** with smooth expiry and zero `ProbeRtt` cliffs.
//! - **Queuing-delay and delay-gradient control** keeping `cwnd` near `1.15 * BDP` under sustained
//!   queuing (`> 10 ms`), keeping Quinn's pacer near `~1.44x` bottleneck instead of `2.5x`.
//! - **ECN CE reaction** (`0.85x`, debounced once per RTT) and **random-vs-congestion loss
//!   discrimination** (`0.90x` when queuing delay `< 6 ms`, `0.75x` when `>= 6 ms`).
//! - **Lock-free [`TransportTelemetry`]** updated on every ACK, congestion event, and MTU update for
//!   upstream bitrate control and datagram pacing.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use quinn::congestion::{Controller, ControllerFactory, ControllerMetrics};
use quinn_proto::RttEstimator;

const BASE_DATAGRAM_SIZE: u64 = 1200;

/// Default initial congestion window (~48 KiB = 40 * 1200 B).
pub const DEFAULT_INITIAL_WINDOW: u64 = 40 * BASE_DATAGRAM_SIZE;

/// Default minimum congestion window (~12 KiB = 10 * 1200 B).
pub const DEFAULT_MIN_WINDOW: u64 = 10 * BASE_DATAGRAM_SIZE;

/// Minimum-RTT cutoff below which a path is treated as a low-latency LAN link.
const LAN_RTT_THRESHOLD: Duration = Duration::from_millis(3);

/// Healthy cruise floor on sub-3 ms LAN links so low-RTT BDP math and idle desktop pauses never
/// collapse CWND to a handful of packets on Gigabit Ethernet.
const LAN_CRUISE_FLOOR: u64 = 256 * 1024;

/// Keep CWND strictly above QUIC's `ack_eliciting_threshold` (`> threshold` triggers an immediate
/// ACK) so a minimum window can never stall waiting for `max_ack_delay`.
const MIN_ACK_WINDOW_PACKETS: u64 = crate::ACK_ELICITING_THRESHOLD + 2;

/// Upper bound on CWND so Quinn's `Pacer` (`window <= u32::MAX`) stays active even on loopback.
const MAX_WINDOW: u64 = 32 * 1024 * 1024;

/// Sanity cap on estimated delivery rate (100 Gbps in bytes/s) to keep `estimated_bps` within `u64`.
const MAX_ESTIMATED_BYTES_PER_SEC: u64 = 12_500_000_000;

/// Bandwidth max-filter horizon in RTT rounds.
const BW_WINDOW_ROUNDS: u64 = 10;

/// Bandwidth max-filter horizon in wall-clock time.
const BW_WINDOW_DURATION: Duration = Duration::from_secs(2);

/// Coalescing span for samples within the same RTT round.
const BW_SAME_ROUND_MERGE_SPAN: Duration = Duration::from_millis(125);

/// Ring capacity for bandwidth window buckets (strictly larger than [`BW_WINDOW_ROUNDS`]).
const BW_BUCKET_COUNT: usize = 16;

/// Sliding window for `min_rtt` expiry (30 s, no `ProbeRtt` cliffs).
const MIN_RTT_WINDOW: Duration = Duration::from_secs(30);

/// Bucket granularity for `min_rtt` expiry (16 buckets * 2 s = 32 s >= 30 s).
const MIN_RTT_BUCKET_SPAN: Duration = Duration::from_secs(2);
const MIN_RTT_BUCKET_COUNT: usize = 16;

/// Queuing delay below which a packet loss is treated as random wireless/WAN loss.
const RANDOM_LOSS_QUEUE_THRESHOLD: Duration = Duration::from_millis(6);

/// Sustained queuing delay threshold that trims CWND toward `1.15 * BDP`.
const QUEUE_TRIM_THRESHOLD: Duration = Duration::from_millis(10);

/// Low queuing delay threshold used for hysteresis and safe upward probing.
const QUEUE_CLEAR_THRESHOLD: Duration = Duration::from_millis(5);

/// Severe queuing delay threshold that drains standing bottleneck queues faster.
const SEVERE_QUEUE_THRESHOLD: Duration = Duration::from_millis(25);

/// Nominal CWND gain over BDP when queuing delay is low (never 2.0).
const CRUISE_CWND_GAIN: f64 = 1.25;

/// Target CWND gain over BDP under sustained queuing delay (`> 10 ms`).
const QUEUE_TRIM_CWND_GAIN: f64 = 1.15;

/// Target CWND gain over BDP under severe rising queuing delay (`> 25 ms`).
const SEVERE_DRAIN_CWND_GAIN: f64 = 0.95;

/// Upper bound on CWND gain over BDP during cruise probing and startup.
const MAX_PROBE_CWND_GAIN: f64 = 1.50;

/// Multiplicative trim applied on ECN CE (debounced once per RTT).
const ECN_BETA: f64 = 0.85;

/// Multiplicative trim applied on random wireless/WAN loss (`queuing_delay < 6 ms`).
const RANDOM_LOSS_BETA: f64 = 0.90;

/// Multiplicative trim applied on congestion loss (`queuing_delay >= 6 ms`).
const CONGESTION_LOSS_BETA: f64 = 0.75;

/// Minimum growth ratio per round required to remain in startup.
const STARTUP_GROWTH_RATIO: f64 = 1.20;

/// Rounds without sufficient bandwidth growth before leaving startup.
const STARTUP_PLATEAU_ROUNDS: u32 = 3;

/// Point-in-time snapshot of live QUIC transport and congestion telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TelemetrySnapshot {
    /// Sliding-window minimum RTT in microseconds (0 before the first ACK).
    pub min_rtt_us: u64,
    /// Smoothed RTT in microseconds (0 before the first ACK).
    pub smoothed_rtt_us: u64,
    /// Estimated bottleneck queuing delay (`latest_rtt - min_rtt`) in microseconds.
    pub queuing_delay_us: u64,
    /// Estimated bottleneck delivery rate in bits per second.
    pub estimated_bps: u64,
    /// Current congestion window in bytes.
    pub cwnd_bytes: u64,
    /// Cumulative ECN Congestion Experienced (CE) events observed.
    pub ecn_ce_events: u64,
    /// Cumulative packet-loss congestion events observed.
    pub loss_events: u64,
    /// Cumulative acknowledged bytes.
    pub acked_bytes: u64,
    /// Current QUIC path MTU (max UDP payload size in bytes).
    pub current_mtu: u32,
    /// True when the latest ACK batch was marked application-limited by QUIC (sender is not
    /// saturating the congestion window, so `estimated_bps` reflects send rate rather than link
    /// capacity).
    pub app_limited: bool,
}

/// Lock-free congestion and path telemetry shared between [`GamingCc`] and higher layers.
#[derive(Debug, Default)]
pub struct TransportTelemetry {
    min_rtt_us: AtomicU64,
    smoothed_rtt_us: AtomicU64,
    queuing_delay_us: AtomicU64,
    estimated_bps: AtomicU64,
    cwnd_bytes: AtomicU64,
    ecn_ce_events: AtomicU64,
    loss_events: AtomicU64,
    acked_bytes: AtomicU64,
    current_mtu: AtomicU32,
    app_limited: AtomicBool,
}

impl TransportTelemetry {
    /// Create a zero-initialized telemetry block.
    pub fn new() -> Self {
        Self::default()
    }

    /// Capture a lock-free snapshot of the latest transport metrics.
    pub fn snapshot(&self) -> TelemetrySnapshot {
        TelemetrySnapshot {
            min_rtt_us: self.min_rtt_us.load(Ordering::Relaxed),
            smoothed_rtt_us: self.smoothed_rtt_us.load(Ordering::Relaxed),
            queuing_delay_us: self.queuing_delay_us.load(Ordering::Relaxed),
            estimated_bps: self.estimated_bps.load(Ordering::Relaxed),
            cwnd_bytes: self.cwnd_bytes.load(Ordering::Relaxed),
            ecn_ce_events: self.ecn_ce_events.load(Ordering::Relaxed),
            loss_events: self.loss_events.load(Ordering::Relaxed),
            acked_bytes: self.acked_bytes.load(Ordering::Relaxed),
            current_mtu: self.current_mtu.load(Ordering::Relaxed),
            app_limited: self.app_limited.load(Ordering::Relaxed),
        }
    }

    /// Reset all gauges and counters (useful when reusing an endpoint for a fresh session).
    pub fn reset(&self) {
        self.min_rtt_us.store(0, Ordering::Relaxed);
        self.smoothed_rtt_us.store(0, Ordering::Relaxed);
        self.queuing_delay_us.store(0, Ordering::Relaxed);
        self.estimated_bps.store(0, Ordering::Relaxed);
        self.cwnd_bytes.store(0, Ordering::Relaxed);
        self.ecn_ce_events.store(0, Ordering::Relaxed);
        self.loss_events.store(0, Ordering::Relaxed);
        self.acked_bytes.store(0, Ordering::Relaxed);
        self.current_mtu.store(0, Ordering::Relaxed);
        self.app_limited.store(false, Ordering::Relaxed);
    }

    fn seed_initial_if_unset(&self, cwnd: u64, mtu: u16) {
        let _ = self
            .cwnd_bytes
            .compare_exchange(0, cwnd, Ordering::Relaxed, Ordering::Relaxed);
        let _ = self.current_mtu.compare_exchange(
            0,
            u32::from(mtu),
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
}

/// Factory constructing [`GamingCc`] instances wired to a shared [`TransportTelemetry`].
#[derive(Debug, Clone)]
pub struct GamingCcFactory {
    telemetry: Arc<TransportTelemetry>,
    initial_window: u64,
    min_window: u64,
}

impl Default for GamingCcFactory {
    fn default() -> Self {
        Self::new(Arc::new(TransportTelemetry::new()))
    }
}

impl GamingCcFactory {
    /// Create a factory with default gaming windows (~48 KiB initial, ~12 KiB minimum) publishing
    /// real-time metrics to `telemetry`.
    pub fn new(telemetry: Arc<TransportTelemetry>) -> Self {
        Self {
            telemetry,
            initial_window: DEFAULT_INITIAL_WINDOW,
            min_window: DEFAULT_MIN_WINDOW,
        }
    }

    /// Override the initial congestion window in bytes (clamped to `[min_window, MAX_WINDOW]`).
    pub fn with_initial_window(mut self, bytes: u64) -> Self {
        self.initial_window = bytes.clamp(self.min_window, MAX_WINDOW);
        self
    }

    /// Override the minimum congestion window in bytes (clamped to `[4 * 1200, initial_window]`).
    pub fn with_min_window(mut self, bytes: u64) -> Self {
        let floor = 4 * BASE_DATAGRAM_SIZE;
        self.min_window = bytes.clamp(floor, MAX_WINDOW);
        self.initial_window = self.initial_window.max(self.min_window);
        self
    }

    /// Return a handle to the lock-free telemetry updated by controllers built from this factory.
    pub fn telemetry(&self) -> Arc<TransportTelemetry> {
        Arc::clone(&self.telemetry)
    }
}

impl ControllerFactory for GamingCcFactory {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(GamingCc::new(self, now, current_mtu))
    }
}

#[derive(Debug, Clone, Copy)]
struct BwSample {
    round: u64,
    time: Instant,
    bytes_per_sec: u64,
}

/// Exact bounded sliding-window maximum filter for delivery-rate samples.
///
/// Expires old peaks once either [`BW_WINDOW_ROUNDS`] RTT rounds or [`BW_WINDOW_DURATION`] of
/// wall-clock time has elapsed.
#[derive(Debug, Clone)]
struct BandwidthWindow {
    samples: [Option<BwSample>; BW_BUCKET_COUNT],
    len: usize,
}

impl Default for BandwidthWindow {
    fn default() -> Self {
        Self {
            samples: [None; BW_BUCKET_COUNT],
            len: 0,
        }
    }
}

impl BandwidthWindow {
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn prune(&mut self, current_round: u64, now: Instant) {
        let mut write = 0usize;
        for read in 0..self.len {
            if let Some(sample) = self.samples[read] {
                let expired_by_round = current_round.saturating_sub(sample.round) >= BW_WINDOW_ROUNDS;
                let expired_by_time = now.saturating_duration_since(sample.time) >= BW_WINDOW_DURATION;
                if !expired_by_round && !expired_by_time {
                    self.samples[write] = Some(sample);
                    write += 1;
                }
            }
        }
        for slot in &mut self.samples[write..self.len] {
            *slot = None;
        }
        self.len = write;
    }

    fn update(&mut self, current_round: u64, now: Instant, bytes_per_sec: u64) {
        if bytes_per_sec == 0 {
            return;
        }
        let clamped = bytes_per_sec.min(MAX_ESTIMATED_BYTES_PER_SEC);
        self.prune(current_round, now);

        if self.len > 0
            && let Some(last) = self.samples[self.len - 1].as_mut()
            && last.round == current_round
            && now.saturating_duration_since(last.time) < BW_SAME_ROUND_MERGE_SPAN
        {
            last.bytes_per_sec = last.bytes_per_sec.max(clamped);
            last.time = now;
            return;
        }

        if self.len == BW_BUCKET_COUNT {
            for i in 1..BW_BUCKET_COUNT {
                self.samples[i - 1] = self.samples[i];
            }
            self.len -= 1;
        }
        self.samples[self.len] = Some(BwSample {
            round: current_round,
            time: now,
            bytes_per_sec: clamped,
        });
        self.len += 1;
    }

    fn max_bytes_per_sec(&self) -> u64 {
        self.samples[..self.len]
            .iter()
            .flatten()
            .map(|s| s.bytes_per_sec)
            .max()
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy)]
struct MinRttBucket {
    start: Instant,
    min_rtt: Duration,
}

/// 30-second bucketed sliding-window `min_rtt` tracker with smooth expiry and zero `ProbeRtt`
/// stalls.
#[derive(Debug, Clone)]
struct MinRttWindow {
    buckets: [Option<MinRttBucket>; MIN_RTT_BUCKET_COUNT],
    len: usize,
}

impl Default for MinRttWindow {
    fn default() -> Self {
        Self {
            buckets: [None; MIN_RTT_BUCKET_COUNT],
            len: 0,
        }
    }
}

impl MinRttWindow {
    fn update(&mut self, now: Instant, sample_rtt: Duration) {
        let mut write = 0usize;
        for read in 0..self.len {
            if let Some(bucket) = self.buckets[read]
                && now.saturating_duration_since(bucket.start) < MIN_RTT_WINDOW
            {
                self.buckets[write] = Some(bucket);
                write += 1;
            }
        }
        for slot in &mut self.buckets[write..self.len] {
            *slot = None;
        }
        self.len = write;

        if self.len > 0
            && let Some(last) = self.buckets[self.len - 1].as_mut()
            && now.saturating_duration_since(last.start) < MIN_RTT_BUCKET_SPAN
        {
            last.min_rtt = last.min_rtt.min(sample_rtt);
            return;
        }

        if self.len == MIN_RTT_BUCKET_COUNT {
            for i in 1..MIN_RTT_BUCKET_COUNT {
                self.buckets[i - 1] = self.buckets[i];
            }
            self.len -= 1;
        }
        self.buckets[self.len] = Some(MinRttBucket {
            start: now,
            min_rtt: sample_rtt,
        });
        self.len += 1;
    }

    fn min_rtt(&self) -> Option<Duration> {
        self.buckets[..self.len]
            .iter()
            .flatten()
            .map(|b| b.min_rtt)
            .min()
    }
}

/// Custom delay-aware, loss-tolerant, ECN-responsive congestion controller for WAN game streaming.
#[derive(Debug, Clone)]
pub struct GamingCc {
    config: Arc<GamingCcFactory>,
    current_mtu: u64,
    cwnd: u64,
    in_startup: bool,

    // Packet-number / round tracking.
    max_sent_pn: u64,
    max_acked_pn: u64,
    round_end_pn: u64,
    round_count: u64,
    bw_at_last_round: u64,
    rounds_without_bw_gain: u32,

    // Delivery-rate epoch state.
    bw_window: BandwidthWindow,
    prev_epoch_ack_time: Option<Instant>,
    prev_epoch_sent_time: Option<Instant>,
    epoch_acked_bytes: u64,

    // RTT and queuing-delay state.
    min_rtt_window: MinRttWindow,
    smoothed_rtt: Option<Duration>,
    last_quinn_rtt: Option<Duration>,
    last_queuing_delay: Duration,
    smoothed_queuing_delay: Duration,
    high_qdelay_streak: u32,
    ack_batches: u64,

    // Congestion reaction debouncing.
    last_congestion_reaction: Option<Instant>,
    last_queue_trim: Option<Instant>,
    last_app_limited: bool,

    // Per-batch ACK accumulators (flushed on `on_end_acks`).
    batch_acked_bytes: u64,
    batch_min_sample_rtt: Option<Duration>,
    batch_earliest_sent: Option<Instant>,
    batch_latest_sent: Option<Instant>,
    batch_quinn_rtt: Option<Duration>,
}

struct AckBatchSummary {
    now: Instant,
    earliest_sent: Instant,
    latest_sent: Instant,
    acked_bytes: u64,
    in_flight: u64,
    min_rtt: Duration,
    queuing_delay: Duration,
    qdelay_rising: bool,
    is_round_start: bool,
    app_limited: bool,
}

impl GamingCc {
    /// Construct a new congestion controller instance from `config`.
    pub fn new(config: Arc<GamingCcFactory>, _now: Instant, current_mtu: u16) -> Self {
        let mtu = u64::from(current_mtu).max(BASE_DATAGRAM_SIZE);
        let min_win = config.min_window.max(MIN_ACK_WINDOW_PACKETS * mtu);
        let init_win = config.initial_window.clamp(min_win, MAX_WINDOW);
        config.telemetry.seed_initial_if_unset(init_win, current_mtu);
        Self {
            config,
            current_mtu: mtu,
            cwnd: init_win,
            in_startup: true,
            max_sent_pn: 0,
            max_acked_pn: 0,
            round_end_pn: 0,
            round_count: 0,
            bw_at_last_round: 0,
            rounds_without_bw_gain: 0,
            bw_window: BandwidthWindow::default(),
            prev_epoch_ack_time: None,
            prev_epoch_sent_time: None,
            epoch_acked_bytes: 0,
            min_rtt_window: MinRttWindow::default(),
            smoothed_rtt: None,
            last_quinn_rtt: None,
            last_queuing_delay: Duration::ZERO,
            smoothed_queuing_delay: Duration::ZERO,
            high_qdelay_streak: 0,
            ack_batches: 0,
            last_congestion_reaction: None,
            last_queue_trim: None,
            last_app_limited: false,
            batch_acked_bytes: 0,
            batch_min_sample_rtt: None,
            batch_earliest_sent: None,
            batch_latest_sent: None,
            batch_quinn_rtt: None,
        }
    }

    fn effective_min_window(&self) -> u64 {
        self.config
            .min_window
            .max(MIN_ACK_WINDOW_PACKETS * self.current_mtu)
    }

    fn debounce_rtt(&self) -> Duration {
        self.min_rtt_window
            .min_rtt()
            .or(self.smoothed_rtt)
            .unwrap_or(Duration::from_millis(20))
            .max(Duration::from_millis(5))
    }

    fn estimated_bytes_per_sec(&self) -> u64 {
        self.bw_window.max_bytes_per_sec()
    }

    fn estimated_bps(&self) -> u64 {
        self.estimated_bytes_per_sec().saturating_mul(8)
    }

    fn compute_bdp(&self, min_rtt: Duration) -> u64 {
        let bw = self.estimated_bytes_per_sec();
        if bw == 0 {
            return 0;
        }
        let rtt_ns = min_rtt.max(Duration::from_micros(200)).as_nanos();
        ((u128::from(bw).saturating_mul(rtt_ns)) / 1_000_000_000) as u64
    }

    fn publish_telemetry(&self) {
        let t = &self.config.telemetry;
        if let Some(min_rtt) = self.min_rtt_window.min_rtt() {
            t.min_rtt_us
                .store(duration_to_us(min_rtt), Ordering::Relaxed);
        }
        if let Some(srtt) = self.smoothed_rtt {
            t.smoothed_rtt_us
                .store(duration_to_us(srtt), Ordering::Relaxed);
        }
        t.queuing_delay_us
            .store(duration_to_us(self.last_queuing_delay), Ordering::Relaxed);
        t.estimated_bps
            .store(self.estimated_bps(), Ordering::Relaxed);
        t.cwnd_bytes.store(self.cwnd, Ordering::Relaxed);
        t.current_mtu
            .store(self.current_mtu as u32, Ordering::Relaxed);
        t.app_limited
            .store(self.last_app_limited, Ordering::Relaxed);
    }

    /// Internal ACK accumulator used by [`Controller::on_ack`] and deterministic unit tests.
    pub(crate) fn record_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        _app_limited: bool,
        quinn_smoothed_rtt: Duration,
    ) {
        if bytes > 0 {
            self.config
                .telemetry
                .acked_bytes
                .fetch_add(bytes, Ordering::Relaxed);
        }
        self.batch_acked_bytes = self.batch_acked_bytes.saturating_add(bytes);
        let sample_rtt = now.saturating_duration_since(sent);
        self.batch_min_sample_rtt = Some(match self.batch_min_sample_rtt {
            Some(prev) => prev.min(sample_rtt),
            None => sample_rtt,
        });
        self.batch_earliest_sent = Some(match self.batch_earliest_sent {
            Some(prev) => prev.min(sent),
            None => sent,
        });
        self.batch_latest_sent = Some(match self.batch_latest_sent {
            Some(prev) => prev.max(sent),
            None => sent,
        });
        self.batch_quinn_rtt = Some(quinn_smoothed_rtt);
    }

    fn update_rtt_and_queuing(&mut self, now: Instant, sample_rtt: Duration) -> (Duration, Duration, bool) {
        self.min_rtt_window.update(now, sample_rtt);
        let min_rtt = self.min_rtt_window.min_rtt().unwrap_or(sample_rtt);

        let quinn_rtt = self.batch_quinn_rtt;
        let next_smoothed = if self.ack_batches == 0 {
            // Quinn calls `RttEstimator::update` immediately after `on_end_acks`, so on the very
            // first ACK batch `quinn_rtt` is still `initial_rtt` (333 ms). Use our direct sample.
            sample_rtt
        } else if let Some(qrtt) = quinn_rtt
            && self.last_quinn_rtt.is_some_and(|prev| prev != qrtt)
        {
            // Quinn updated its ACK-delay-compensated smoothed RTT since the previous batch.
            qrtt
        } else {
            let prev = self.smoothed_rtt.unwrap_or(sample_rtt);
            (prev.saturating_mul(7).saturating_add(sample_rtt)) / 8
        };
        self.smoothed_rtt = Some(next_smoothed);
        if let Some(qrtt) = quinn_rtt {
            self.last_quinn_rtt = Some(qrtt);
        }

        let prev_qdelay = self.last_queuing_delay;
        let queuing_delay = sample_rtt.saturating_sub(min_rtt);
        let qdelay_rising = queuing_delay > prev_qdelay;
        self.last_queuing_delay = queuing_delay;
        self.smoothed_queuing_delay = if self.ack_batches == 0 {
            queuing_delay
        } else {
            (self
                .smoothed_queuing_delay
                .saturating_mul(3)
                .saturating_add(queuing_delay))
                / 4
        };

        if queuing_delay > QUEUE_TRIM_THRESHOLD {
            self.high_qdelay_streak = self.high_qdelay_streak.saturating_add(1);
        } else if queuing_delay <= QUEUE_CLEAR_THRESHOLD {
            self.high_qdelay_streak = 0;
        } else {
            self.high_qdelay_streak = self.high_qdelay_streak.saturating_sub(1);
        }

        self.ack_batches = self.ack_batches.saturating_add(1);
        (min_rtt, queuing_delay, qdelay_rising)
    }

    fn update_bandwidth(&mut self, batch: &AckBatchSummary) {
        if batch.acked_bytes == 0 {
            return;
        }

        match (self.prev_epoch_ack_time, self.prev_epoch_sent_time) {
            (None, _) | (_, None) => {
                self.prev_epoch_ack_time = Some(batch.now);
                self.prev_epoch_sent_time = Some(batch.latest_sent);
                self.epoch_acked_bytes = 0;

                // Seed an initial conservative estimate on the very first ACK batch if it spans
                // non-zero flight time so BDP calculations are available immediately.
                let span = batch.now.saturating_duration_since(batch.earliest_sent);
                if self.bw_window.is_empty() && !span.is_zero() {
                    let seed = rate_bytes_per_sec(batch.acked_bytes, span);
                    if seed > 0 {
                        self.bw_window.update(self.round_count, batch.now, seed);
                    }
                }
            }
            (Some(prev_ack), Some(prev_sent)) => {
                // Detect genuine application idle gaps where nothing was in flight between the
                // previous epoch's ACK and this batch's earliest send, so idle silence never
                // drags the delivery-rate sample down artificially.
                let idle_gap_limit = self
                    .smoothed_rtt
                    .unwrap_or(batch.min_rtt)
                    .saturating_mul(4)
                    .max(Duration::from_millis(250));
                if batch.earliest_sent.saturating_duration_since(prev_ack) > idle_gap_limit {
                    self.prev_epoch_ack_time = Some(batch.now);
                    self.prev_epoch_sent_time = Some(batch.latest_sent);
                    self.epoch_acked_bytes = 0;
                    return;
                }

                self.epoch_acked_bytes = self.epoch_acked_bytes.saturating_add(batch.acked_bytes);

                let ack_elapsed = batch.now.saturating_duration_since(prev_ack);
                let send_elapsed = batch.latest_sent.saturating_duration_since(prev_sent);
                let interval = ack_elapsed.max(send_elapsed);
                let min_epoch =
                    (batch.min_rtt / 2).clamp(Duration::from_millis(5), Duration::from_millis(100));

                if (batch.is_round_start || ack_elapsed >= min_epoch) && !interval.is_zero() {
                    let sample_bw = rate_bytes_per_sec(self.epoch_acked_bytes, interval);
                    let cur_max = self.bw_window.max_bytes_per_sec();
                    // Always record samples when network-limited, when queuing indicates we are
                    // actively saturating the bottleneck (at least half of CWND in flight), or
                    // when an app-limited burst proves higher capacity than our previous peak.
                    // Never allow idle/app-limited traffic experiencing Wi-Fi or peer max_ack_delay
                    // jitter to overwrite and expire a higher measured capacity.
                    let saturating_queue = batch.queuing_delay >= QUEUE_TRIM_THRESHOLD
                        && batch.in_flight >= self.cwnd / 2;
                    let accept_sample =
                        !batch.app_limited || sample_bw >= cur_max || saturating_queue;
                    if accept_sample && sample_bw > 0 {
                        self.bw_window
                            .update(self.round_count, batch.now, sample_bw);
                    }
                    self.prev_epoch_ack_time = Some(batch.now);
                    self.prev_epoch_sent_time = Some(batch.latest_sent);
                    self.epoch_acked_bytes = 0;
                }
            }
        }
    }

    fn update_startup_state(&mut self, is_round_start: bool, app_limited: bool) {
        if !self.in_startup || !is_round_start || app_limited {
            return;
        }
        let bw = self.estimated_bytes_per_sec();
        if bw == 0 {
            return;
        }
        let target = (self.bw_at_last_round as f64 * STARTUP_GROWTH_RATIO) as u64;
        if bw >= target && bw > self.bw_at_last_round {
            self.bw_at_last_round = bw;
            self.rounds_without_bw_gain = 0;
        } else {
            self.rounds_without_bw_gain = self.rounds_without_bw_gain.saturating_add(1);
            if self.rounds_without_bw_gain >= STARTUP_PLATEAU_ROUNDS {
                self.in_startup = false;
            }
        }
    }

    fn update_cwnd(&mut self, batch: &AckBatchSummary) {
        let min_win = self.effective_min_window();
        let ack_headroom = 4 * self.current_mtu;
        let bdp = self.compute_bdp(batch.min_rtt);
        let debounce = self.debounce_rtt();

        let active_pipe = !batch.app_limited || batch.in_flight >= self.cwnd / 2;
        let sustained_queue =
            self.high_qdelay_streak >= 2 && self.smoothed_queuing_delay > QUEUE_TRIM_THRESHOLD;

        if active_pipe && sustained_queue && batch.queuing_delay > QUEUE_TRIM_THRESHOLD {
            self.in_startup = false;
            let can_trim = self
                .last_queue_trim
                .is_none_or(|t| batch.now.saturating_duration_since(t) >= debounce);
            if can_trim {
                let severe = batch.queuing_delay > SEVERE_QUEUE_THRESHOLD;
                let target_gain = if severe && batch.qdelay_rising {
                    SEVERE_DRAIN_CWND_GAIN
                } else {
                    QUEUE_TRIM_CWND_GAIN
                };
                if bdp > 0 {
                    let target = ((bdp as f64 * target_gain) as u64).max(min_win);
                    if self.cwnd > target {
                        let factor = if severe { 0.85 } else { 0.90 };
                        let stepped = (self.cwnd as f64 * factor) as u64;
                        self.cwnd = stepped.max(target);
                    } else if severe {
                        self.cwnd = ((self.cwnd as f64 * 0.88) as u64).max(min_win);
                    }
                } else {
                    self.cwnd = ((self.cwnd as f64 * 0.90) as u64).max(min_win);
                }
                self.last_queue_trim = Some(batch.now);
            }
            self.cwnd = self.cwnd.clamp(min_win, MAX_WINDOW);
            return;
        }

        // Healthy queue: grow cleanly toward BDP-derived cruise target (never 2.0 * BDP). On
        // sub-3 ms LANs keep a burst-friendly cruise floor so Gigabit Ethernet isn't starved by
        // tiny sub-ms BDP estimates or delayed-ACK stalls.
        let lan_floor = if batch.min_rtt < LAN_RTT_THRESHOLD {
            LAN_CRUISE_FLOOR.max(min_win)
        } else {
            min_win
        };
        let cruise_target = if bdp > 0 {
            ((bdp as f64 * CRUISE_CWND_GAIN) as u64)
                .saturating_add(ack_headroom)
                .max(lan_floor)
        } else {
            0
        };
        let max_cruise_cap = if bdp > 0 {
            ((bdp as f64 * MAX_PROBE_CWND_GAIN) as u64)
                .saturating_add(ack_headroom)
                .max(lan_floor)
        } else {
            MAX_WINDOW
        };

        if self.in_startup {
            if active_pipe && batch.queuing_delay <= QUEUE_TRIM_THRESHOLD {
                // Brisk 1.5x/RTT startup growth without TCP's 2x overshoot burst; never shrink
                // CWND below its current value during healthy startup rounds.
                let grown = self.cwnd.saturating_add(batch.acked_bytes / 2);
                self.cwnd = if bdp > 0 && self.round_count >= 2 {
                    grown.min(max_cruise_cap.max(self.cwnd))
                } else {
                    grown
                };
            }
        } else if bdp > 0 {
            // Keep healthy high-BDP probing capped at max_cruise_cap (1.5x BDP), but allow
            // clean active rounds to probe up to 2x initial_window so a temporary stall cannot
            // trap CWND at min_win via a decayed low-BDP estimate.
            let probe_cap = max_cruise_cap
                .max(self.config.initial_window.saturating_mul(2))
                .min(MAX_WINDOW);
            if self.cwnd > max_cruise_cap
                && (batch.queuing_delay > QUEUE_CLEAR_THRESHOLD
                    || batch.app_limited
                    || self.cwnd > probe_cap)
            {
                // Bandwidth estimate decayed downward under queuing/app-limited traffic, or we
                // probed past our upper probe bound; smoothly settle CWND back toward cruise_target.
                if batch.is_round_start {
                    let excess = self.cwnd - cruise_target;
                    self.cwnd = self
                        .cwnd
                        .saturating_sub((excess / 4).max(self.current_mtu))
                        .max(cruise_target);
                }
            } else if self.cwnd < cruise_target {
                if active_pipe {
                    let grown = self.cwnd.saturating_add((batch.acked_bytes / 2).max(1));
                    self.cwnd = grown.min(cruise_target);
                }
            } else if !batch.app_limited
                && batch.queuing_delay <= QUEUE_CLEAR_THRESHOLD
                && batch.is_round_start
                && self
                    .last_congestion_reaction
                    .is_none_or(|t| {
                        batch.now.saturating_duration_since(t) >= debounce.saturating_mul(2)
                    })
            {
                // Probe above stale low-BDP estimates so a temporary stall cannot trap CWND at
                // min_win; step briskly until back to initial_window, then additively.
                let step = if self.cwnd < self.config.initial_window {
                    (self.cwnd / 4).max(2 * self.current_mtu)
                } else {
                    2 * self.current_mtu
                };
                self.cwnd = self.cwnd.saturating_add(step).min(probe_cap);
            }
        } else if !batch.app_limited
            && batch.is_round_start
            && batch.queuing_delay <= QUEUE_CLEAR_THRESHOLD
        {
            self.cwnd = self.cwnd.saturating_add(self.current_mtu);
        }

        self.cwnd = self.cwnd.clamp(min_win, MAX_WINDOW);
    }
}

impl Controller for GamingCc {
    fn on_sent(&mut self, _now: Instant, _bytes: u64, last_packet_number: u64) {
        self.max_sent_pn = self.max_sent_pn.max(last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.record_ack(now, sent, bytes, app_limited, rtt.get());
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        let batch_acked = self.batch_acked_bytes;
        let sample_rtt = self.batch_min_sample_rtt;
        let earliest_sent = self.batch_earliest_sent;
        let latest_sent = self.batch_latest_sent;

        self.batch_acked_bytes = 0;
        self.batch_min_sample_rtt = None;
        self.batch_earliest_sent = None;
        self.batch_latest_sent = None;
        self.batch_quinn_rtt = None;

        if let Some(largest) = largest_packet_num_acked {
            self.max_acked_pn = self.max_acked_pn.max(largest);
        }

        let mut is_round_start = false;
        if batch_acked > 0 && self.max_acked_pn > self.round_end_pn {
            self.round_count = self.round_count.saturating_add(1);
            self.round_end_pn = self.max_sent_pn.max(self.max_acked_pn);
            is_round_start = true;
        }

        if let (Some(sample_rtt), Some(earliest_sent), Some(latest_sent)) =
            (sample_rtt, earliest_sent, latest_sent)
        {
            self.last_app_limited = app_limited;
            let (min_rtt, queuing_delay, qdelay_rising) =
                self.update_rtt_and_queuing(now, sample_rtt);
            let batch = AckBatchSummary {
                now,
                earliest_sent,
                latest_sent,
                acked_bytes: batch_acked,
                in_flight,
                min_rtt,
                queuing_delay,
                qdelay_rising,
                is_round_start,
                app_limited,
            };
            self.update_bandwidth(&batch);
            self.update_startup_state(is_round_start, app_limited);
            self.update_cwnd(&batch);
        }

        self.publish_telemetry();
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        // Per quinn-proto's Controller contract, `lost_bytes == 0` (without persistent congestion)
        // denotes an Explicit Congestion Notification (ECN CE) event.
        let is_ecn = lost_bytes == 0 && !is_persistent_congestion;

        if is_ecn {
            self.config
                .telemetry
                .ecn_ce_events
                .fetch_add(1, Ordering::Relaxed);
        } else {
            self.config
                .telemetry
                .loss_events
                .fetch_add(1, Ordering::Relaxed);
        }

        self.in_startup = false;
        let min_win = self.effective_min_window();

        if is_persistent_congestion {
            self.cwnd = min_win;
            self.last_congestion_reaction = Some(now);
            self.publish_telemetry();
            return;
        }

        let debounce = self.debounce_rtt();
        let in_debounce = self.last_congestion_reaction.is_some_and(|last| {
            sent <= last || now.saturating_duration_since(last) < debounce
        });

        if !in_debounce {
            let beta = if is_ecn {
                ECN_BETA
            } else {
                let effective_qdelay = self.last_queuing_delay.max(self.smoothed_queuing_delay);
                if effective_qdelay < RANDOM_LOSS_QUEUE_THRESHOLD {
                    RANDOM_LOSS_BETA
                } else {
                    CONGESTION_LOSS_BETA
                }
            };
            self.cwnd = ((self.cwnd as f64 * beta) as u64).max(min_win);
            self.last_congestion_reaction = Some(now);
        }

        self.publish_telemetry();
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.current_mtu = u64::from(new_mtu).max(BASE_DATAGRAM_SIZE);
        let min_win = self.effective_min_window();
        self.cwnd = self.cwnd.max(min_win);
        self.publish_telemetry();
    }

    fn window(&self) -> u64 {
        self.cwnd
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut m = ControllerMetrics::default();
        m.congestion_window = self.window();
        let bps = self.estimated_bps();
        if bps > 0 {
            m.pacing_rate = Some(bps);
        }
        m
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.config.initial_window.max(self.effective_min_window())
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

fn rate_bytes_per_sec(bytes: u64, interval: Duration) -> u64 {
    let ns = interval.as_nanos();
    if ns == 0 || bytes == 0 {
        return 0;
    }
    let bps = (u128::from(bytes).saturating_mul(1_000_000_000)) / ns;
    bps.min(u128::from(MAX_ESTIMATED_BYTES_PER_SEC)) as u64
}

fn duration_to_us(d: Duration) -> u64 {
    d.as_micros().min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive one simulated RTT round: `packets` datagrams of `pkt_size` sent across `interval` and
    /// acknowledged after `rtt` (so the most recently sent packet measures exact `rtt`).
    fn drive_round(
        cc: &mut GamingCc,
        pn: &mut u64,
        now: &mut Instant,
        interval: Duration,
        rtt: Duration,
        bytes_this_round: u64,
        app_limited: bool,
    ) {
        let pkt_size = 1200u64;
        let packets = (bytes_this_round / pkt_size).max(1);
        let batch_send_start = *now;
        let last_idx = packets.saturating_sub(1);
        let send_time = |i: u64| {
            if last_idx == 0 {
                batch_send_start + interval
            } else {
                let offset_ns = (interval.as_nanos() * u128::from(i)) / u128::from(last_idx);
                batch_send_start + Duration::from_nanos(offset_ns as u64)
            }
        };
        for i in 0..packets {
            *pn += 1;
            cc.on_sent(send_time(i), pkt_size, *pn);
        }
        *now = batch_send_start + interval;
        let ack_time = *now + rtt;
        // Acknowledge the whole round in one batch at `ack_time`.
        for i in 0..packets {
            cc.record_ack(ack_time, send_time(i), pkt_size, app_limited, rtt);
        }
        cc.on_end_acks(ack_time, bytes_this_round, app_limited, Some(*pn));
    }

    #[test]
    fn bandwidth_estimator_decays_after_peak_drops() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        let mut pn = 0u64;
        let mut now = t0;
        let rtt = Duration::from_millis(20);

        // Phase 1: 40 Mbps = 5_000_000 B/s -> 100_000 B per 20 ms round.
        for _ in 0..6 {
            drive_round(&mut cc, &mut pn, &mut now, rtt, rtt, 100_000, false);
        }
        let peak_bps = telemetry.snapshot().estimated_bps;
        assert!(
            (32_000_000..=48_000_000).contains(&peak_bps),
            "expected ~40 Mbps peak, got {peak_bps} bps"
        );

        // Phase 2: Bandwidth drops to 10 Mbps = 1_250_000 B/s -> 25_000 B per 20 ms round.
        // Run 14 rounds (> BW_WINDOW_ROUNDS = 10) so all 40 Mbps buckets expire cleanly.
        for _ in 0..14 {
            drive_round(&mut cc, &mut pn, &mut now, rtt, rtt, 25_000, false);
        }
        let decayed_bps = telemetry.snapshot().estimated_bps;
        assert!(
            (8_000_000..=13_000_000).contains(&decayed_bps),
            "expected bandwidth to decay cleanly to ~10 Mbps, got {decayed_bps} bps (peak was {peak_bps})"
        );
        assert!(
            decayed_bps < peak_bps / 2,
            "old peak did not decay: peak={peak_bps}, decayed={decayed_bps}"
        );
    }

    #[test]
    fn random_loss_with_low_queuing_delay_does_not_collapse_cwnd() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        let mut pn = 0u64;
        let mut now = t0;
        let rtt = Duration::from_millis(20);

        // Warm up to establish min_rtt = 20 ms and CWND above initial window.
        for _ in 0..8 {
            drive_round(&mut cc, &mut pn, &mut now, rtt, rtt, 100_000, false);
        }
        let before = cc.window();
        assert!(before >= 80_000, "expected warmed-up cwnd, got {before}");
        assert!(
            telemetry.snapshot().queuing_delay_us < 6_000,
            "expected low queuing delay before random loss"
        );

        // Random wireless loss with ~0 ms queuing delay should apply gentle 0.90x trim (not 50%).
        let loss_time = now + rtt + Duration::from_millis(2);
        cc.on_congestion_event(loss_time, now, false, 1200);
        let after = cc.window();
        let expected = (before as f64 * RANDOM_LOSS_BETA) as u64;
        assert!(
            after.abs_diff(expected) <= 2,
            "random loss expected ~0.90x ({expected}), got {after} (before={before})"
        );
        assert!(
            after > (before * 80) / 100,
            "random loss must not collapse cwnd: before={before}, after={after}"
        );
        assert_eq!(telemetry.snapshot().loss_events, 1);
        assert_eq!(telemetry.snapshot().ecn_ce_events, 0);

        // Second loss within the same RTT must be debounced (CWND unchanged, counter incremented).
        cc.on_congestion_event(loss_time + Duration::from_millis(3), now, false, 1200);
        assert_eq!(cc.window(), after, "same-RTT loss should be debounced");
        assert_eq!(telemetry.snapshot().loss_events, 2);
    }

    #[test]
    fn congestion_loss_and_sustained_queuing_trim_cwnd_cleanly() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        let mut pn = 0u64;
        let mut now = t0;
        let base_rtt = Duration::from_millis(20);

        // Establish 40 Mbps baseline (BDP = 100_000 B at 20 ms min_rtt).
        for _ in 0..8 {
            drive_round(&mut cc, &mut pn, &mut now, base_rtt, base_rtt, 100_000, false);
        }
        let baseline_cwnd = cc.window();
        assert!(
            baseline_cwnd <= 165_000,
            "CWND should stay well below BBR's 2.0*BDP (200 KB), got {baseline_cwnd}"
        );

        // Inject sustained 15 ms queuing delay (RTT = 35 ms vs 20 ms min_rtt).
        let bloated_rtt = Duration::from_millis(35);
        for _ in 0..8 {
            drive_round(&mut cc, &mut pn, &mut now, base_rtt, bloated_rtt, 100_000, false);
        }
        let trimmed_cwnd = cc.window();
        let snap = telemetry.snapshot();
        assert!(
            snap.queuing_delay_us >= 14_000,
            "expected >=14ms queuing delay in telemetry, got {}",
            snap.queuing_delay_us
        );
        assert!(
            trimmed_cwnd < baseline_cwnd,
            "sustained queuing delay should trim cwnd: baseline={baseline_cwnd}, trimmed={trimmed_cwnd}"
        );
        // Should sit near 1.15 * BDP (~115 KB), never 2.0 * BDP (200 KB).
        assert!(
            trimmed_cwnd <= 125_000,
            "trimmed cwnd should converge toward ~1.15*BDP (~115 KB), got {trimmed_cwnd}"
        );

        // Now trigger packet loss while queuing delay is >= 6 ms -> congestion loss (0.75x).
        let loss_time = now + bloated_rtt + Duration::from_millis(25);
        cc.on_congestion_event(loss_time, now + Duration::from_millis(25), false, 2400);
        let after_congestion_loss = cc.window();
        let expected = (trimmed_cwnd as f64 * CONGESTION_LOSS_BETA) as u64;
        assert!(
            after_congestion_loss.abs_diff(expected) <= 2,
            "congestion loss expected ~0.75x ({expected}), got {after_congestion_loss}"
        );
    }

    #[test]
    fn ecn_ce_applies_gentle_trim_and_updates_telemetry() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        let mut pn = 0u64;
        let mut now = t0;
        let rtt = Duration::from_millis(20);

        for _ in 0..8 {
            drive_round(&mut cc, &mut pn, &mut now, rtt, rtt, 100_000, false);
        }
        let before = cc.window();

        // ECN CE is signalled by Quinn with `lost_bytes == 0` and `is_persistent_congestion == false`.
        let ecn_time = now + rtt + Duration::from_millis(2);
        cc.on_congestion_event(ecn_time, now, false, 0);
        let after = cc.window();
        let expected = (before as f64 * ECN_BETA) as u64;
        assert!(
            after.abs_diff(expected) <= 2,
            "ECN CE expected 0.85x ({expected}), got {after} (before={before})"
        );
        let snap = telemetry.snapshot();
        assert_eq!(snap.ecn_ce_events, 1);
        assert_eq!(snap.loss_events, 0);
        assert_eq!(snap.cwnd_bytes, after);

        // Debounced within the same RTT.
        cc.on_congestion_event(ecn_time + Duration::from_millis(5), now, false, 0);
        assert_eq!(cc.window(), after);
        assert_eq!(telemetry.snapshot().ecn_ce_events, 2);

        // After >= 1 RTT, a fresh ECN CE trims again.
        let next_ecn = ecn_time + Duration::from_millis(25);
        cc.on_congestion_event(next_ecn, ecn_time + Duration::from_millis(5), false, 0);
        let expected_second = (after as f64 * ECN_BETA) as u64;
        assert!(
            cc.window().abs_diff(expected_second) <= 2,
            "post-debounce ECN CE expected {expected_second}, got {}",
            cc.window()
        );
        assert_eq!(telemetry.snapshot().ecn_ce_events, 3);
    }

    #[test]
    fn min_rtt_window_expires_smoothly_without_probe_rtt_cliffs() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        let mut pn = 0u64;
        let mut now = t0;
        let step = Duration::from_millis(200);

        // Run for 20 seconds at 20 Mbps (500 KB per 200 ms, BDP = 50 KB at 20 ms RTT), verifying
        // CWND never experiences a 10-second ProbeRtt cliff.
        let mut min_cwnd_seen = u64::MAX;
        for i in 0..100 {
            drive_round(&mut cc, &mut pn, &mut now, step, Duration::from_millis(20), 500_000, false);
            if i >= 5 {
                min_cwnd_seen = min_cwnd_seen.min(cc.window());
            }
        }
        assert_eq!(telemetry.snapshot().min_rtt_us, 20_000);
        assert!(
            min_cwnd_seen >= DEFAULT_INITIAL_WINDOW,
            "unexpected ProbeRtt CWND cliff during 20s steady run: min_cwnd={min_cwnd_seen}"
        );

        // Route permanently shifts to 35 ms RTT. For the next 33 seconds (> MIN_RTT_WINDOW = 30 s),
        // the old 20 ms buckets must smoothly expire without any CWND cliff.
        for _ in 0..165 {
            drive_round(&mut cc, &mut pn, &mut now, step, Duration::from_millis(35), 500_000, false);
            assert!(
                cc.window() >= DEFAULT_INITIAL_WINDOW,
                "CWND must stay healthy without ProbeRtt cliffs during min_rtt expiry, got {}",
                cc.window()
            );
        }
        let snap = telemetry.snapshot();
        assert_eq!(
            snap.min_rtt_us, 35_000,
            "expected min_rtt to smoothly expire from 20 ms to 35 ms after >30 s, got {}",
            snap.min_rtt_us
        );
        assert_eq!(
            snap.queuing_delay_us, 0,
            "once min_rtt adapts to the new route baseline, queuing delay returns to 0"
        );
    }

    #[test]
    fn telemetry_snapshot_tracks_mtu_acked_bytes_and_persistent_congestion() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(
            GamingCcFactory::new(Arc::clone(&telemetry))
                .with_min_window(12_000)
                .with_initial_window(48_000),
        );
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);

        let initial = telemetry.snapshot();
        assert_eq!(initial.cwnd_bytes, 48_000);
        assert_eq!(initial.current_mtu, 1200);
        assert_eq!(initial.acked_bytes, 0);

        cc.on_mtu_update(1400);
        assert_eq!(telemetry.snapshot().current_mtu, 1400);

        let mut pn = 0u64;
        let mut now = t0;
        let rtt = Duration::from_millis(25);
        drive_round(&mut cc, &mut pn, &mut now, rtt, rtt, 24_000, false);
        let snap = telemetry.snapshot();
        assert_eq!(snap.acked_bytes, 24_000);
        assert_eq!(snap.min_rtt_us, 25_000);
        assert_eq!(snap.smoothed_rtt_us, 25_000);
        assert!(snap.estimated_bps > 0);
        assert_eq!(snap.cwnd_bytes, cc.window());

        // Persistent congestion collapses CWND to min_window.
        cc.on_congestion_event(now + rtt, now, true, 12_000);
        assert_eq!(cc.window(), 12_000);
        assert_eq!(telemetry.snapshot().cwnd_bytes, 12_000);
        assert_eq!(telemetry.snapshot().loss_events, 1);

        // Controller metrics and clone_box preserve state and shared telemetry.
        let metrics = cc.metrics();
        assert_eq!(metrics.congestion_window, 12_000);
        assert!(metrics.pacing_rate.is_some());
        let cloned = cc.clone_box();
        assert_eq!(cloned.window(), 12_000);
    }

    #[test]
    fn bandwidth_window_expires_by_time_even_under_slow_rounds() {
        let mut bw = BandwidthWindow::default();
        let t0 = Instant::now();
        bw.update(1, t0, 5_000_000);
        assert_eq!(bw.max_bytes_per_sec(), 5_000_000);

        // Within 2 s and within 10 rounds, peak is retained.
        bw.update(2, t0 + Duration::from_secs(1), 1_000_000);
        assert_eq!(bw.max_bytes_per_sec(), 5_000_000);

        // Past BW_WINDOW_DURATION (2 s), even with only 2 rounds elapsed, the old peak expires.
        bw.update(3, t0 + Duration::from_millis(2100), 1_000_000);
        assert_eq!(bw.max_bytes_per_sec(), 1_000_000);
    }

    #[test]
    fn app_limited_idle_with_wifi_jitter_preserves_bandwidth_and_cwnd() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        let mut pn = 0u64;
        let mut now = t0;
        let base_rtt = Duration::from_millis(32);

        // Phase 1: Active 25 Mbps stream (~100 KB per 32 ms round) establishes baseline capacity.
        for _ in 0..8 {
            drive_round(&mut cc, &mut pn, &mut now, base_rtt, base_rtt, 100_000, false);
        }
        let active_snap = telemetry.snapshot();
        assert!(!active_snap.app_limited);
        let active_bw = active_snap.estimated_bps;
        let active_cwnd = cc.window();
        assert!(active_bw >= 20_000_000, "expected ~25 Mbps active estimate, got {active_bw}");

        // Phase 2: Screen goes mostly still (~300 kbps = 1200 B per 32 ms) with 12 ms Wi-Fi +
        // peer max_ack_delay jitter for > 3 seconds (past BW_WINDOW_DURATION). Neither estimated
        // bandwidth nor CWND should collapse from app-limited jitter.
        let jitter_rtt = Duration::from_millis(44);
        for _ in 0..100 {
            drive_round(&mut cc, &mut pn, &mut now, base_rtt, jitter_rtt, 1_200, true);
        }
        let idle_snap = telemetry.snapshot();
        assert!(idle_snap.app_limited, "expected app_limited telemetry flag during idle phase");
        assert_eq!(
            idle_snap.estimated_bps, active_bw,
            "app-limited jitter must not overwrite estimated_bps with idle send rate"
        );
        assert_eq!(
            cc.window(),
            active_cwnd,
            "app-limited jitter must not collapse cwnd"
        );
    }

    #[test]
    fn isolated_wifi_awdl_pause_does_not_collapse_cwnd() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        let mut pn = 0u64;
        let mut now = t0;
        let base_rtt = Duration::from_millis(6);
        let pause_rtt = Duration::from_millis(75);

        // Warm up at ~40 Mbps (30 KB per 6 ms round).
        for _ in 0..10 {
            drive_round(&mut cc, &mut pn, &mut now, base_rtt, base_rtt, 30_000, false);
        }
        let warmed_cwnd = cc.window();
        assert!(warmed_cwnd >= 40_000, "expected warmed cwnd, got {warmed_cwnd}");

        // Alternate clean 6 ms rounds with isolated single-round 75 ms AWDL radio pauses.
        for _ in 0..8 {
            drive_round(&mut cc, &mut pn, &mut now, base_rtt, pause_rtt, 30_000, false);
            for _ in 0..4 {
                drive_round(&mut cc, &mut pn, &mut now, base_rtt, base_rtt, 30_000, false);
            }
        }
        assert!(
            cc.window() >= (warmed_cwnd * 80) / 100,
            "isolated AWDL pauses collapsed cwnd: warmed={warmed_cwnd}, after={}",
            cc.window()
        );
    }

    #[test]
    fn cwnd_escapes_low_bdp_after_temporary_stall() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        let mut pn = 0u64;
        let mut now = t0;
        let base_rtt = Duration::from_millis(6);

        // Trigger persistent congestion so CWND drops to min_win (12 KiB).
        cc.on_congestion_event(now + base_rtt, now, true, 1200);
        assert_eq!(cc.window(), DEFAULT_MIN_WINDOW);

        // Drive low-rate rounds (~1.6 Mbps = 1200 B per 6 ms) so estimated_bps decays low enough
        // that max_cruise_cap is clamped down to min_win.
        for _ in 0..16 {
            drive_round(&mut cc, &mut pn, &mut now, base_rtt, base_rtt, 1_200, false);
        }
        let low_cwnd = cc.window();
        assert!(low_cwnd >= DEFAULT_MIN_WINDOW);

        // Subsequent clean, non-app-limited rounds must escape low-BDP lock-in above initial_window.
        for _ in 0..24 {
            drive_round(&mut cc, &mut pn, &mut now, base_rtt, base_rtt, 12_000, false);
        }
        assert!(
            cc.window() > DEFAULT_INITIAL_WINDOW,
            "cwnd stayed trapped at low BDP: after={}",
            cc.window()
        );
    }

    #[test]
    fn sub_ms_lan_keeps_burst_cwnd_above_delayed_ack_threshold_and_never_collapses_to_min_window() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);
        cc.on_mtu_update(1452);
        let mut pn = 0u64;
        let mut now = t0;
        let lan_rtt = Duration::from_micros(360);

        // Drive active 30 Mbps+ bursts on a 0.36 ms LAN (BDP is only ~1.35 KB at 30 Mbps).
        let mut min_seen = u64::MAX;
        for _ in 0..40 {
            drive_round(&mut cc, &mut pn, &mut now, Duration::from_millis(4), lan_rtt, 15_000, false);
            min_seen = min_seen.min(cc.window());
        }
        assert!(
            min_seen > DEFAULT_MIN_WINDOW,
            "sub-ms LAN cwnd must never collapse to DEFAULT_MIN_WINDOW ({DEFAULT_MIN_WINDOW}), min_seen={min_seen}"
        );
        assert!(
            cc.window() >= LAN_CRUISE_FLOOR,
            "sub-ms LAN cwnd should reach LAN_CRUISE_FLOOR ({LAN_CRUISE_FLOOR}), got {}",
            cc.window()
        );

        // Still desktop / app-limited pauses must keep the LAN cruise floor intact.
        for _ in 0..100 {
            drive_round(&mut cc, &mut pn, &mut now, Duration::from_millis(32), lan_rtt, 1_452, true);
            assert!(
                cc.window() >= LAN_CRUISE_FLOOR,
                "idle desktop on sub-ms LAN must not drop cwnd below LAN_CRUISE_FLOOR ({LAN_CRUISE_FLOOR}), got {}",
                cc.window()
            );
        }
    }

    #[test]
    fn min_window_always_exceeds_ack_eliciting_threshold_at_lan_mtu() {
        let telemetry = Arc::new(TransportTelemetry::new());
        let factory = Arc::new(GamingCcFactory::new(Arc::clone(&telemetry)));
        let t0 = Instant::now();
        let mut cc = GamingCc::new(factory, t0, 1200);

        for mtu in [1452u16, 4000u16] {
            cc.on_mtu_update(mtu);
            let immediate_ack_bytes = (crate::ACK_ELICITING_THRESHOLD + 1) * u64::from(mtu);
            assert!(
                cc.effective_min_window() > immediate_ack_bytes,
                "effective_min_window ({}) must exceed ({}+1)*{} ({immediate_ack_bytes})",
                cc.effective_min_window(),
                crate::ACK_ELICITING_THRESHOLD,
                mtu
            );
        }
    }
}
