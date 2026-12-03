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

use std::collections::VecDeque;

/// How far back an answer counts. Pings go once a second, so this is about 30 of them: enough
/// that one quiet moment on the network is nearly always among them, short enough that drift of
/// 40 ppm moves the clocks only 1.2 ms in it.
pub const WINDOW_US: u64 = 30_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    /// When the answer came back, on this side's clock.
    at_us: u64,
    rtt_us: u64,
    offset_us: i64,
}

/// The offset to the host's clock, from the best recent Pong.
#[derive(Debug, Default)]
pub struct HostClock {
    samples: VecDeque<Sample>,
    /// The estimate last handed out, to tell a change.
    current: Option<(i64, u64)>,
}

impl HostClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// A Pong: when the Ping left (`client_us`) and came back (`back_us`), on this side's clock,
    /// and the host's clock when it answered. Returns the new (offset, round trip) if the
    /// estimate changed.
    pub fn pong(&mut self, client_us: u64, back_us: u64, host_us: u64) -> Option<(i64, u64)> {
        let rtt_us = back_us.saturating_sub(client_us);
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
}
