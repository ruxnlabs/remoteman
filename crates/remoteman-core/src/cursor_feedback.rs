//! Cursor positions confirmed by the host. A delayed packet must never move
//! the pointer backwards or make a cursor reappear after a game has hidden it.
use std::time::{Duration, Instant};

use crate::{CursorAt, media::seq_is_newer};

pub(crate) struct Sender {
    numbered: bool,
    last: Option<(CursorAt, Option<u64>)>,
    sequence: u32,
    repeat: Option<Instant>,
    resume: Option<Instant>,
}

impl Sender {
    pub(crate) fn new(numbered: bool) -> Self {
        Self {
            numbered,
            last: None,
            sequence: 0,
            repeat: None,
            resume: None,
        }
    }

    pub(crate) fn motion_valid(&self, now: Instant) -> bool {
        self.resume.is_none_or(|t| now >= t)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn interrupt(&mut self, now: Instant) {
        // Longer than the viewer's 80 ms horizon. Even a lost reset packet
        // should leave no trainable movement spanning a refused injection.
        self.interrupt_for(now, Duration::from_millis(100));
    }

    pub(crate) fn interrupt_for(&mut self, now: Instant, duration: Duration) {
        self.resume = Some(now + duration);
        self.repeat = None;
    }

    pub(crate) fn next_repeat_at(&self) -> Option<Instant> {
        self.repeat
    }

    pub(crate) fn poll_repeat(&mut self, now: Instant) -> Option<Vec<u8>> {
        if !self.numbered || !self.repeat.is_some_and(|due| now >= due) {
            return None;
        }
        self.repeat = None;
        let (at, motion) = self.last?;
        Some(at.write_feedback(self.sequence, motion))
    }

    pub(crate) fn sample(&mut self, at: CursorAt, now: Instant, motion: Option<u64>) -> Option<Vec<u8>> {
        // A game can keep its invisible pointer pinned while consuming raw
        // motion. No acknowledgement or redraw is needed until it reappears.
        let motion = if self.numbered && at.visible && self.motion_valid(now) { motion } else { None };
        if self.last != Some((at, motion)) {
            self.last = Some((at, motion));
            if !self.numbered {
                return Some(at.write());
            }
            self.sequence = self.sequence.wrapping_add(1);
            // Windows keeps sampling at rest. Use the first stable sample
            // after 8 ms to repair lost final feedback without a new timer.
            self.repeat = Some(now + Duration::from_millis(8));
        } else if self.repeat.is_some_and(|due| now >= due) {
            self.repeat = None;
        } else {
            return None;
        }
        Some(at.write_feedback(self.sequence, motion))
    }
}

#[derive(Default)]
pub(crate) struct Receiver {
    last: Option<u32>,
    early: Option<(CursorAt, u32, Option<u64>)>,
}

impl Receiver {
    pub(crate) fn stream(&mut self, epoch: u16) -> Option<(CursorAt, Option<u64>)> {
        let (at, seq, motion) = self.early?;
        if at.epoch == epoch {
            self.early = None;
            if seq_is_newer(seq, self.last) {
                self.last = Some(seq);
                return Some((at, motion));
            }
        } else if at.epoch.wrapping_sub(epoch) >= 0x8000 {
            self.early = None;
        }
        None
    }

    pub(crate) fn receive(&mut self, d: &[u8], epoch: Option<u16>) -> Option<(CursorAt, Option<u64>)> {
        let (at, sequence, motion) = CursorAt::parse_feedback(d).ok()?;
        if let Some(seq) = sequence {
            if !seq_is_newer(seq, self.last) {
                return None;
            }
            if Some(at.epoch) != epoch {
                // Both copies may beat the stream announcement. Retain one
                // sample without advancing the current stream's sequence.
                if epoch.is_none_or(|e| at.epoch.wrapping_sub(e) < 0x8000)
                    && seq_is_newer(seq, self.early.map(|(_, n, _)| n))
                {
                    self.early = Some((at, seq, motion));
                }
                return None;
            }
            self.last = Some(seq);
        } else if epoch.is_none() || self.last.is_some() {
            return None;
        }
        Some((at, motion))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const POS: CursorAt = CursorAt {
        epoch: 1,
        visible: true,
        x: 0.1,
        y: 0.2,
    };

    #[test]
    fn lost_stop_repaired_once_and_delayed_position_cannot_undo_hide() {
        let mut tx = Sender::new(true);
        let mut rx = Receiver::default();
        let now = Instant::now();
        let old = tx.sample(POS, now, None).unwrap();
        let stop = CursorAt { x: 0.7, ..POS };
        let lost = tx.sample(stop, now + Duration::from_millis(1), None).unwrap();
        assert_eq!(CursorAt::parse(&lost).unwrap(), stop);
        assert!(tx.sample(stop, now + Duration::from_millis(8), None).is_none());
        let repair = tx.sample(stop, now + Duration::from_millis(9), None).unwrap();
        assert_eq!(repair, lost);
        assert_eq!(rx.receive(&repair, Some(1)), Some((stop, None)));
        assert!(tx.sample(stop, now + Duration::from_secs(1), None).is_none());
        let hidden = CursorAt { visible: false, ..stop };
        let hide = tx.sample(hidden, now + Duration::from_secs(2), None).unwrap();
        assert_eq!(rx.receive(&hide, Some(1)), Some((hidden, None)));
        for packet in [old, lost, repair, hide] {
            assert_eq!(rx.receive(&packet, Some(1)), None);
        }
    }

    #[test]
    fn early_position_waits_for_stream_and_preserves_newest_hide_across_wrap() {
        let mut rx = Receiver::default();
        let old = CursorAt { epoch: u16::MAX, ..POS };
        let next = CursorAt { epoch: 0, ..POS };
        let hidden = CursorAt { visible: false, ..next };
        assert_eq!(rx.receive(&old.write_feedback(7, Some(0)), None), None);
        assert_eq!(rx.stream(old.epoch), Some((old, Some(0))));
        for packet in [hidden.write_numbered(10), next.write_numbered(9), hidden.write_numbered(10)] {
            assert_eq!(rx.receive(&packet, Some(old.epoch)), None);
        }
        assert_eq!(rx.receive(&old.write_numbered(8), Some(old.epoch)), Some((old, None)));
        assert_eq!(rx.stream(0), Some((hidden, None)));
        assert_eq!(rx.stream(0), None);
        assert_eq!(rx.receive(&next.write_numbered(9), Some(0)), None);
        assert_eq!(rx.receive(&old.write_numbered(11), Some(0)), None);
        assert_eq!(rx.stream(old.epoch), None);
    }

    #[test]
    fn refused_motion_pauses_acknowledgement_but_not_positions() {
        let mut tx = Sender::new(true);
        let now = Instant::now();
        tx.sample(POS, now, Some(1)).unwrap();
        tx.interrupt(now);
        let reset = tx.sample(POS, now, Some(2)).unwrap();
        assert_eq!(CursorAt::parse_feedback(&reset).unwrap().2, None);
        let moved = CursorAt { x: 0.3, ..POS };
        let next = tx.sample(moved, now + Duration::from_millis(99), Some(3)).unwrap();
        assert_eq!(CursorAt::parse_feedback(&next).unwrap(), (moved, Some(3), None));
        let resumed = tx.sample(moved, now + Duration::from_millis(100), Some(3)).unwrap();
        assert_eq!(CursorAt::parse_feedback(&resumed).unwrap().2, Some(3));
    }

    #[test]
    fn hidden_motion_does_not_trigger_feedback() {
        let mut tx = Sender::new(true);
        let now = Instant::now();
        let hidden = CursorAt { visible: false, ..POS };
        let packet = tx.sample(hidden, now, Some(1)).unwrap();
        assert_eq!(CursorAt::parse_feedback(&packet).unwrap().2, None);
        assert!(tx.sample(hidden, now, Some(2)).is_none());
        let shown = tx.sample(POS, now, Some(2)).unwrap();
        assert_eq!(CursorAt::parse_feedback(&shown).unwrap().2, Some(2));
    }

    #[test]
    fn motion_alone_advances_feedback_and_restarts_the_repeat() {
        let mut tx = Sender::new(true);
        let mut rx = Receiver::default();
        let now = Instant::now();
        let first = tx.sample(POS, now, Some(0)).unwrap();
        assert_eq!(rx.receive(&first, Some(1)), Some((POS, Some(0))));
        let motion = Some(1_u64 << 40);
        let update = tx.sample(POS, now + Duration::from_millis(1), motion).unwrap();
        assert!(tx.sample(POS, now + Duration::from_millis(8), motion).is_none());
        let repair = tx.sample(POS, now + Duration::from_millis(9), motion).unwrap();
        assert_eq!(repair, update);
        assert!(rx.receive(&repair[..23], Some(1)).is_none());
        assert!(rx.receive(&repair, Some(2)).is_none());
        assert_eq!(rx.receive(&repair, Some(1)), Some((POS, motion)));
        assert!(rx.receive(&update, Some(1)).is_none());
        assert!(rx.receive(&first, Some(1)).is_none());
        assert!(tx.sample(POS, now + Duration::from_secs(1), motion).is_none());
    }

    #[test]
    fn legacy_wrap_epoch_and_truncation() {
        let mut rx = Receiver::default();
        let mut tx = Sender::new(false);
        let d = tx.sample(POS, Instant::now(), Some(1)).unwrap();
        assert_eq!(d, POS.write());
        assert_eq!(rx.receive(&d, Some(1)), Some((POS, None)));
        assert!(tx.sample(POS, Instant::now() + Duration::from_secs(1), Some(2)).is_none());
        let numbered = POS.write_numbered(u32::MAX);
        assert!(rx.receive(&numbered[..15], Some(1)).is_none());
        assert!(rx.receive(&numbered, Some(2)).is_none());
        assert_eq!(rx.receive(&numbered, Some(1)), Some((POS, None)));
        assert!(rx.receive(&d, Some(1)).is_none());
        assert_eq!(rx.receive(&POS.write_numbered(0), Some(1)), Some((POS, None)));
        assert!(rx.receive(&numbered, Some(1)).is_none());
    }

    #[test]
    fn poll_repeat_fires_8ms_repair_without_follow_up_sample() {
        let mut tx = Sender::new(true);
        let mut rx = Receiver::default();
        let now = Instant::now();
        assert_eq!(tx.next_repeat_at(), None);
        assert_eq!(tx.poll_repeat(now), None);

        let initial = tx.sample(POS, now, Some(42)).unwrap();
        let due = tx.next_repeat_at().expect("repeat timer must be armed");
        assert_eq!(due, now + Duration::from_millis(8));
        assert_eq!(tx.poll_repeat(now + Duration::from_millis(7)), None);
        assert_eq!(tx.next_repeat_at(), Some(due));

        let repair = tx.poll_repeat(now + Duration::from_millis(8)).expect("repair copy must fire");
        assert_eq!(repair, initial);
        assert_eq!(tx.next_repeat_at(), None);
        assert_eq!(tx.poll_repeat(now + Duration::from_secs(1)), None);
        assert_eq!(rx.receive(&repair, Some(1)), Some((POS, Some(42))));
        // Duplicate original arriving later is ignored.
        assert_eq!(rx.receive(&initial, Some(1)), None);

        // Legacy unnumbered sender never arms a repeat timer.
        let mut legacy = Sender::new(false);
        assert!(legacy.sample(POS, now, Some(1)).is_some());
        assert_eq!(legacy.next_repeat_at(), None);
        assert_eq!(legacy.poll_repeat(now + Duration::from_secs(1)), None);
    }

    #[test]
    fn interrupt_for_scales_pause_window_and_clears_pending_repeat() {
        let mut tx = Sender::new(true);
        let now = Instant::now();
        tx.sample(POS, now, Some(10)).unwrap();
        assert!(tx.next_repeat_at().is_some());

        tx.interrupt_for(now, Duration::from_millis(320));
        assert_eq!(tx.next_repeat_at(), None);
        assert!(!tx.motion_valid(now + Duration::from_millis(319)));
        assert!(tx.motion_valid(now + Duration::from_millis(320)));

        let during = tx.sample(CursorAt { x: 0.4, ..POS }, now + Duration::from_millis(200), Some(11)).unwrap();
        assert_eq!(CursorAt::parse_feedback(&during).unwrap().2, None);
        let after = tx.sample(CursorAt { x: 0.4, ..POS }, now + Duration::from_millis(320), Some(11)).unwrap();
        assert_eq!(CursorAt::parse_feedback(&after).unwrap().2, Some(11));
    }
}
