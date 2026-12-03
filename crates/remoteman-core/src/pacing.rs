//! Showing pictures evenly: when to put each one on the screen so that they are as far apart
//! there as they were when the host captured them.
//!
//! A viewer that shows each picture the moment it comes shows the network's unevenness with it:
//! pictures captured 10 ms apart arrive 6 and 14 ms apart, and on a screen with a fixed refresh
//! that becomes one refresh, then two. This holds each picture until a fixed time after its
//! capture (the delay), so the gaps on screen are the gaps at capture. The price is the delay:
//! about as long as the slowest of the recent pictures took to get here, so most of them wait a
//! little. For those who would rather have it even than soonest ("Smooth"); off, a viewer shows
//! pictures as they come.
//!
//! The delay follows the link: it is what nearly all (95 in 100) of the last two seconds'
//! pictures took from capture to being ready to draw, plus a millisecond. It goes up at once
//! when pictures take longer and comes down slowly, and is never more than a few frame times
//! above the quickest recent picture, so a bad moment costs a late picture, not a lasting lag.
//!
//! This needs the host's clock (`clock::HostClock`), and one that follows drift: a frozen offset
//! would move every picture's capture time by 2.4 ms a minute.

use std::collections::VecDeque;

/// Added to what the pictures took, in microseconds: room for the drawing itself.
const MARGIN_US: i64 = 1_000;
/// How fast the delay comes down towards what it could be, per picture.
const EASE: f64 = 0.02;
/// This many pictures in a row slower than the delay allows for, and the link (or the clock)
/// has changed for good: start again from them.
const LATE_RUN: u32 = 10;

#[derive(Debug)]
pub struct Pacer {
    /// What the recent pictures took from capture to being ready to draw, in microseconds.
    recent: VecDeque<i64>,
    /// How many to keep: about two seconds of them.
    keep: usize,
    /// The stream's frame time, in microseconds.
    interval_us: i64,
    /// From capture to the screen, in microseconds; none until the first picture.
    delay_us: Option<f64>,
    /// When the last picture was due, on this side's clock.
    last_due_us: u64,
    /// Pictures in a row that took longer than the quickest recent one plus the room.
    late_run: u32,
}

impl Pacer {
    /// For a stream of `refresh` pictures a second at most.
    pub fn new(refresh: u32) -> Self {
        let refresh = refresh.clamp(1, 1000);
        Self { recent: VecDeque::new(), keep: (refresh as usize * 2).max(60), interval_us: 1_000_000 / refresh as i64, delay_us: None, last_due_us: 0, late_run: 0 }
    }

    /// The most the delay may be above the quickest recent picture: two frame times, but at
    /// least 8 ms (a 240 Hz stream's jitter isn't smaller for its frames being closer) and at
    /// most 34 (two frames at 60).
    fn room_us(&self) -> i64 {
        (2 * self.interval_us).clamp(8_000, 34_000)
    }

    /// A picture is ready to draw at `now_us` (this side's clock) and was captured `age_us` ago
    /// (negative: not known, there is no clock yet). Returns how long to wait before showing
    /// it, in microseconds: 0 for at once (it is late, or its age isn't known).
    pub fn wait_us(&mut self, now_us: u64, age_us: i64) -> u64 {
        if age_us < 0 {
            return 0;
        }
        // The ages lean on the host's clock as estimated here, and that estimate moves: by
        // hundreds of milliseconds a second or so into a session, when the first good Pong
        // replaces one that waited behind the connection's setup (seen on a Mac: twenty pictures
        // "425 ms old", then 5), and a little whenever a better Pong comes. A picture much
        // quicker than every recent one, or a run of them all much slower, is such a move (or
        // another route): what came before says nothing about now, so start again from here.
        // Otherwise the delay would sit at the old ages and come down a fiftieth a picture,
        // holding pictures for seconds.
        if let Some(quickest) = self.recent.iter().copied().min() {
            let room = self.room_us();
            self.late_run = if age_us > quickest + room { self.late_run + 1 } else { 0 };
            if age_us + room < quickest || self.late_run >= LATE_RUN {
                self.recent.clear();
                self.delay_us = None;
                self.late_run = 0;
                // What is already promised to the screen stays in order; nothing is held for it.
                self.last_due_us = self.last_due_us.min(now_us);
            }
        }
        if self.recent.len() == self.keep {
            self.recent.pop_front();
        }
        self.recent.push_back(age_us);
        let mut sorted: Vec<i64> = self.recent.iter().copied().collect();
        sorted.sort_unstable();
        let quickest = sorted[0];
        let most = sorted[((sorted.len() - 1) as f64 * 0.95).round() as usize];
        let want = (most + MARGIN_US).min(quickest + self.room_us()) as f64;
        let delay = match self.delay_us {
            Some(d) if want < d => d - (d - want) * EASE,
            _ => want,
        };
        self.delay_us = Some(delay);
        // Due at its capture plus the delay; never before the one before it.
        let due = (now_us as i64 - age_us + delay as i64).max(0) as u64;
        let due = due.max(self.last_due_us);
        self.last_due_us = due.max(now_us);
        due.saturating_sub(now_us)
    }

    /// From capture to the screen as it stands, in microseconds (0 before the first picture).
    pub fn delay_us(&self) -> u64 {
        self.delay_us.map_or(0, |d| d.max(0.0) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small generator of the same numbers each run (xorshift), 0 to 1.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn spread(times: &[u64]) -> f64 {
        let gaps: Vec<f64> = times.windows(2).map(|w| (w[1] - w[0]) as f64).collect();
        let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
        (gaps.iter().map(|g| (g - mean).powi(2)).sum::<f64>() / gaps.len() as f64).sqrt()
    }

    /// Pictures captured every `every` µs that take `took(i)` µs to get here: when they came
    /// and when they were shown, leaving out the first second while the delay settles.
    fn run(refresh: u32, every: u64, n: usize, mut took: impl FnMut(usize) -> u64) -> (Vec<u64>, Vec<u64>, Pacer) {
        let mut pacer = Pacer::new(refresh);
        let (mut came, mut shown) = (Vec::new(), Vec::new());
        let mut last = 0;
        for i in 0..n {
            let captured = 1_000_000 + i as u64 * every;
            // In order: one is never ready before the one before it.
            let now = (captured + took(i)).max(last);
            last = now;
            let wait = pacer.wait_us(now, (now - captured) as i64);
            if captured >= 2_000_000 {
                came.push(now);
                shown.push(now + wait);
            }
        }
        (came, shown, pacer)
    }

    #[test]
    fn uneven_arrivals_are_shown_evenly() {
        // 100 a second over a link that takes 4 to 10 ms.
        let mut rng = Rng(0x2545F4914F6CDD1D);
        let (came, shown, pacer) = run(144, 10_000, 1000, |_| 4_000 + (rng.next() * 6_000.0) as u64);
        assert!(spread(&came) > 2_000.0, "arrivals spread {}", spread(&came));
        assert!(spread(&shown) < 600.0, "shown spread {}", spread(&shown));
        // The delay is about the slowest of them, not more.
        assert!((9_000..=11_500).contains(&pacer.delay_us()), "delay {}", pacer.delay_us());
    }

    #[test]
    fn a_steady_link_costs_a_millisecond() {
        let (came, shown, pacer) = run(120, 8_333, 600, |_| 5_000);
        assert_eq!(pacer.delay_us(), 6_000);
        assert!(came.iter().zip(&shown).all(|(c, s)| s - c == 1_000));
    }

    #[test]
    fn two_that_come_together_are_shown_a_frame_apart() {
        // Every tenth picture is held up for a frame time and comes with the next.
        let (_, shown, _) = run(100, 10_000, 600, |i| if i % 10 == 0 { 15_000 } else { 5_000 });
        let gaps: Vec<u64> = shown.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().all(|g| (9_000..=11_000).contains(g)), "gaps {:?}", &gaps[..20]);
    }

    #[test]
    fn a_bad_moment_is_a_late_picture_and_not_a_lasting_lag() {
        // One picture in 300 takes 80 ms: more than the room, so it is shown at once when it
        // comes, and the delay stays near the ordinary pictures'.
        let mut pacer = Pacer::new(60);
        let mut last_wait = 0;
        for i in 0..900u64 {
            let captured = i * 16_667;
            let took = if i % 300 == 299 { 80_000 } else { 6_000 };
            let wait = pacer.wait_us(captured + took, took as i64);
            if took == 80_000 {
                assert_eq!(wait, 0);
            }
            last_wait = wait;
        }
        assert!(pacer.delay_us() <= 6_000 + 34_000);
        let _ = last_wait;
        // And it comes back down: two seconds later the late ones are forgotten.
        for i in 900..1200u64 {
            pacer.wait_us(i * 16_667 + 6_000, 6_000);
        }
        assert!(pacer.delay_us() < 8_000, "delay {}", pacer.delay_us());
    }

    #[test]
    fn the_delay_goes_up_at_once_and_comes_down_slowly() {
        let mut pacer = Pacer::new(60);
        for i in 0..200u64 {
            pacer.wait_us(i * 16_667 + 5_000, 5_000);
        }
        assert_eq!(pacer.delay_us(), 6_000);
        // The link gets slower by 10 ms: 95 in 100 means a few pictures in, not the first.
        for i in 200..230u64 {
            pacer.wait_us(i * 16_667 + 15_000, 15_000);
        }
        assert_eq!(pacer.delay_us(), 16_000);
        // And quick again: still above for a while.
        for i in 230..260u64 {
            pacer.wait_us(i * 16_667 + 5_000, 5_000);
        }
        assert!(pacer.delay_us() > 10_000);
    }

    #[test]
    fn a_clock_that_is_put_right_starts_the_delay_again() {
        // Twenty pictures that seem 425 ms old (a poor first clock estimate), then the truth.
        let mut pacer = Pacer::new(120);
        for i in 0..20u64 {
            pacer.wait_us(1_000_000 + i * 8_333 + 425_000, 425_000);
        }
        assert!(pacer.delay_us() > 400_000);
        let mut most = 0;
        for i in 20..140u64 {
            most = most.max(pacer.wait_us(1_000_000 + i * 8_333 + 5_000, 5_000));
        }
        assert_eq!(pacer.delay_us(), 6_000);
        assert_eq!(most, 1_000, "a picture was held {most} us");
        // And the other way: the clock moves so that every picture seems 60 ms older.
        let mut waits = Vec::new();
        for i in 140..200u64 {
            waits.push(pacer.wait_us(1_000_000 + i * 8_333 + 65_000, 65_000));
        }
        assert_eq!(pacer.delay_us(), 66_000);
        // Ten shown at once, and even again from the eleventh.
        assert!(waits[..9].iter().all(|w| *w == 0));
        assert!(waits[10..].iter().all(|w| *w == 1_000), "{waits:?}");
    }

    #[test]
    fn no_clock_means_at_once() {
        let mut pacer = Pacer::new(60);
        assert_eq!(pacer.wait_us(1_000_000, -1), 0);
        assert_eq!(pacer.delay_us(), 0);
    }
}
