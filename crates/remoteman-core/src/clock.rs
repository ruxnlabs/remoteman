//! The host's clock as seen from here: an offset to add to this side's microseconds to get the
//! host's, from the Ping/Pong exchange.
//!
//! The Pong with the shortest round trip gives the best estimate (the least time spent waiting
//! somewhere, so the least room for the two legs to differ). It used to be the shortest since the
//! connection began, which froze the offset after the first minute while the two clocks, each
//! steady but neither kept in step with the other, kept drifting apart: about 40 ppm, 2.4 ms a
//! minute, 150 ms an hour (issue #37). Now it is the shortest of the last `WINDOW`: a few-hour
//! session stays within about half a round trip of the truth, and the offset follows the drift in
//! small steps instead of not at all.
//!
//! Alongside clock offset tracking, [`HostClock`] keeps a bounded 64-sample sliding ring of recent
//! RTT measurements for exact P50/P95 percentiles and RFC 3550-style EWMA jitter ([`RttStats`]).

use std::collections::VecDeque;

/// How far back an answer counts. Pings go once a second, so this is about 30 of them: enough
/// that one quiet moment on the network is nearly always among them, short enough that drift of
/// 40 ppm moves the clocks only 1.2 ms in it.
pub const WINDOW_US: u64 = 30_000_000;

/// Number of recent RTT samples retained for percentile statistics.
pub const RTT_RING_CAPACITY: usize = 64;

/// Summary statistics over recent Ping/Pong round-trip times, in microseconds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RttStats {
    pub min_us: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub jitter_us: u64,
    pub samples: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    /// When the answer came back, on this side's clock.
    at_us: u64,
    rtt_us: u64,
    offset_us: i64,
}

/// The offset to the host's clock, from the best recent Pong, plus recent RTT percentile and
/// jitter telemetry.
#[derive(Debug)]
pub struct HostClock {
    samples: VecDeque<Sample>,
    /// The estimate last handed out, to tell a change.
    current: Option<(i64, u64)>,
    /// Bounded sliding ring of the most recent [`RTT_RING_CAPACITY`] RTT samples (microseconds).
    rtt_ring: [u64; RTT_RING_CAPACITY],
    rtt_head: usize,
    rtt_len: usize,
    /// Previous RTT sample for RFC 3550 inter-sample jitter calculation.
    prev_rtt_us: Option<u64>,
    /// RFC 3550 EWMA jitter estimate (`J <- J + (|D| - J) / 16`), in microseconds.
    jitter_us: f64,
}

impl Default for HostClock {
    fn default() -> Self {
        Self::new()
    }
}

impl HostClock {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::new(),
            current: None,
            rtt_ring: [0; RTT_RING_CAPACITY],
            rtt_head: 0,
            rtt_len: 0,
            prev_rtt_us: None,
            jitter_us: 0.0,
        }
    }

    /// A Pong: when the Ping left (`client_us`) and came back (`back_us`), on this side's clock,
    /// and the host's clock when it answered. Returns the new (offset, round trip) if the
    /// estimate changed.
    pub fn pong(&mut self, client_us: u64, back_us: u64, host_us: u64) -> Option<(i64, u64)> {
        let rtt_us = back_us.saturating_sub(client_us);
        self.record_rtt(rtt_us);
        let offset_us = host_us as i64 - ((client_us + back_us) / 2) as i64;
        // Older answers out, but always keep the newest, however long the gap was.
        while self.samples.front().is_some_and(|s| back_us.saturating_sub(s.at_us) > WINDOW_US) {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample { at_us: back_us, rtt_us, offset_us });
        // The shortest round trip; of equals, the newest (it has drifted least).
        let best = self.samples.iter().rev().min_by_key(|s| s.rtt_us).copied()?;
        let now = (best.offset_us, best.rtt_us);
        if self.current == Some(now) {
            return None;
        }
        self.current = Some(now);
        Some(now)
    }

    /// The offset to add to this side's microseconds for the host's, once a Pong has come.
    pub fn offset_us(&self) -> Option<i64> {
        self.current.map(|c| c.0)
    }

    /// The most recently observed round-trip time in microseconds, if any Pong has arrived.
    pub fn latest_rtt_us(&self) -> Option<u64> {
        self.prev_rtt_us
    }

    /// Exact sorted min/P50/P95 RTT and RFC 3550 EWMA jitter over the recent 64-sample sliding
    /// ring. Returns all zeros before any Pong is recorded.
    pub fn rtt_stats(&self) -> RttStats {
        let n = self.rtt_len;
        if n == 0 {
            return RttStats::default();
        }
        let mut sorted = [0u64; RTT_RING_CAPACITY];
        sorted[..n].copy_from_slice(&self.rtt_ring[..n]);
        let slice = &mut sorted[..n];
        slice.sort_unstable();
        let p50_idx = (n * 50).div_ceil(100).saturating_sub(1);
        let p95_idx = (n * 95).div_ceil(100).saturating_sub(1);
        RttStats {
            min_us: slice[0],
            p50_us: slice[p50_idx],
            p95_us: slice[p95_idx],
            jitter_us: self.jitter_us.round() as u64,
            samples: n as u32,
        }
    }

    fn record_rtt(&mut self, rtt_us: u64) {
        if let Some(prev) = self.prev_rtt_us {
            let diff = rtt_us.abs_diff(prev) as f64;
            self.jitter_us += (diff - self.jitter_us) / 16.0;
        }
        self.prev_rtt_us = Some(rtt_us);
        self.rtt_ring[self.rtt_head] = rtt_us;
        self.rtt_head = (self.rtt_head + 1) % RTT_RING_CAPACITY;
        if self.rtt_len < RTT_RING_CAPACITY {
            self.rtt_len += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host whose clock runs `ppm` faster than this side's, `start` ahead of it.
    fn host_at(client_us: u64, start: i64, ppm: f64) -> u64 {
        (start + client_us as i64 + (client_us as f64 * ppm / 1e6) as i64) as u64
    }

    /// Ping once a second for `seconds`, with a round trip that is mostly `rtt` and now and then
    /// shorter (every `quiet` pings, `rtt / 4`). Returns the error of the estimate at the end.
    fn run(seconds: u64, ppm: f64, rtt: u64, quiet: u64) -> i64 {
        let mut clock = HostClock::new();
        let start = 5_000_000i64;
        let mut last = 0u64;
        for i in 0..seconds {
            let sent = i * 1_000_000;
            let r = if i % quiet == 0 { rtt / 4 } else { rtt };
            // The host answers halfway.
            let host = host_at(sent + r / 2, start, ppm);
            clock.pong(sent, sent + r, host);
            last = sent + r;
        }
        let truth = host_at(last, start, ppm) as i64 - last as i64;
        clock.offset_us().unwrap() - truth
    }

    #[test]
    fn follows_drift_over_hours() {
        // Issue #37: 40 ppm over two hours is 288 ms; the estimate stays within a round trip's
        // worth of the truth plus the drift over one window.
        let err = run(2 * 3600, 40.0, 3_000, 7);
        assert!(err.abs() < 3_000, "off by {err} us after two hours");
    }

    #[test]
    fn the_old_way_would_have_drifted() {
        // The same session with an unlimited window: what the core did before.
        let mut best = u64::MAX;
        let mut offset = 0i64;
        let (start, ppm, rtt) = (5_000_000i64, 40.0, 3_000u64);
        let mut last = 0;
        for i in 0..7200u64 {
            let sent = i * 1_000_000;
            let r = if i == 3 { rtt / 4 } else { rtt };
            let host = host_at(sent + r / 2, start, ppm) as i64;
            if r < best {
                best = r;
                offset = host - ((sent + sent + r) / 2) as i64;
            }
            last = sent + r;
        }
        let truth = host_at(last, start, ppm) as i64 - last as i64;
        assert!((offset - truth).abs() > 250_000);
        assert!(run(7200, ppm, rtt, 1_000_000).abs() < 3_000);
    }

    #[test]
    fn a_long_gap_keeps_the_newest() {
        let mut c = HostClock::new();
        assert!(c.pong(0, 1_000, 10_500).is_some());
        assert_eq!(c.offset_us(), Some(10_000));
        // A minute later, with a worse round trip: still the newest, so it counts.
        assert_eq!(c.pong(60_000_000, 60_004_000, 60_012_000), Some((10_000, 4_000)));
    }

    #[test]
    fn the_same_estimate_is_not_said_twice() {
        let mut c = HostClock::new();
        assert!(c.pong(0, 1_000, 10_500).is_some());
        // A worse answer in the window: the estimate stays.
        assert_eq!(c.pong(1_000_000, 1_005_000, 1_012_500), None);
    }

    #[test]
    fn rtt_stats_computes_exact_percentiles_and_evicts_old_samples() {
        let mut c = HostClock::new();
        assert_eq!(c.rtt_stats(), RttStats::default());

        // Single sample.
        c.pong(0, 25_000, 12_500);
        assert_eq!(
            c.rtt_stats(),
            RttStats { min_us: 25_000, p50_us: 25_000, p95_us: 25_000, jitter_us: 0, samples: 1 }
        );

        // Feed 64 distinct samples (1_000..=64_000 us in reverse order) to verify sorting and
        // ring wraparound evicting the initial 25_000 us sample.
        for i in 0..RTT_RING_CAPACITY {
            let rtt = ((RTT_RING_CAPACITY - i) as u64) * 1_000;
            let sent = ((i + 1) as u64) * 1_000_000;
            c.pong(sent, sent + rtt, sent + rtt / 2);
        }
        let stats = c.rtt_stats();
        assert_eq!(stats.samples, RTT_RING_CAPACITY as u32);
        assert_eq!(stats.min_us, 1_000);
        // 50th percentile of 1..=64 is 32_000 us (index 31).
        assert_eq!(stats.p50_us, 32_000);
        // 95th percentile of 1..=64 is 61_000 us (index 60).
        assert_eq!(stats.p95_us, 61_000);

        // Overwrite the entire 64-sample ring with a clean 12 ms path: old 64 ms tail is evicted.
        for i in 0..RTT_RING_CAPACITY {
            let sent = (100 + i as u64) * 1_000_000;
            c.pong(sent, sent + 12_000, sent + 6_000);
        }
        let after = c.rtt_stats();
        assert_eq!(after.samples, 64);
        assert_eq!(after.min_us, 12_000);
        assert_eq!(after.p50_us, 12_000);
        assert_eq!(after.p95_us, 12_000);
    }

    #[test]
    fn rtt_stats_rfc3550_jitter_tracks_step_and_converges() {
        let mut c = HostClock::new();
        // Constant 20 ms RTT => zero jitter.
        for i in 0..32u64 {
            let sent = i * 1_000_000;
            c.pong(sent, sent + 20_000, sent + 10_000);
        }
        assert_eq!(c.rtt_stats().jitter_us, 0);

        // Alternating 20 ms and 28 ms RTT => |D| = 8_000 us every sample.
        // First step raises J from 0 to 8_000 / 16 = 500 us.
        c.pong(32_000_000, 32_028_000, 32_014_000);
        assert_eq!(c.rtt_stats().jitter_us, 500);

        // Over 120 samples, RFC 3550 EWMA converges tightly to 8_000 us.
        for i in 33..153u64 {
            let rtt = if i % 2 == 0 { 28_000 } else { 20_000 };
            let sent = i * 1_000_000;
            c.pong(sent, sent + rtt, sent + rtt / 2);
        }
        let stats = c.rtt_stats();
        assert!(
            stats.jitter_us.abs_diff(8_000) <= 50,
            "expected RFC 3550 jitter near 8000 us, got {}",
            stats.jitter_us
        );
        assert_eq!(stats.min_us, 20_000);
        assert_eq!(stats.p95_us, 28_000);
    }
}
