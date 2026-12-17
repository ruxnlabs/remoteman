//! An optional shortcut for the same events carried by the reliable input stream.
//! Both ends count stream records from zero. Only a contiguous prefix may run early.
use std::collections::VecDeque;

use crate::{Event, media};

pub(crate) const FEATURE: &str = "input_preview_v1";
pub(crate) const CURSOR_MOTION: &str = "cursor_motion_v1";
pub(crate) const CURSOR_ABSOLUTE: &str = "cursor_absolute_v1";
pub(crate) const BUTTON_AT: &str = "input_button_at_v1";
pub(crate) const RELATIVE_START: &str = "input_relative_start_v1";
pub(crate) const CURSOR_CLICK: &str = "cursor_click_v1";
pub(crate) const POINTER_CURVE: &str = "pointer_curve_v1";

const HEADER: usize = 10;
const WINDOW: usize = 8;
const MAX_PACKET: usize = HEADER + WINDOW * 11;
const MAX_LEAD: u64 = 64;

/// Highest input extension supported by this endpoint. Each level includes
/// the preceding ones. Both peers must agree before the host enables it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum InputMode {
    #[default]
    Legacy,
    Ordered,
    Motion,
    Clicks,
}

impl InputMode {
    pub(crate) fn negotiate(self, features: &[String], preview: bool, motion: bool, click: bool) -> Self {
        let has = |name| features.iter().any(|f| f == name);
        if !has("input") || !(preview || motion || click) {
            Self::Legacy
        } else if !has("cursor") || !(motion || click) {
            self.min(Self::Ordered)
        } else if click {
            self
        } else {
            self.min(Self::Motion)
        }
    }

    pub(crate) fn advertise(self, features: &mut Vec<String>) {
        if self >= Self::Ordered && features.iter().any(|f| f == "input") {
            features.push(FEATURE.into());
            if self >= Self::Motion && features.iter().any(|f| f == "cursor") {
                features.push(CURSOR_MOTION.into());
                if self == Self::Clicks {
                    features.push(CURSOR_CLICK.into());
                }
            }
        }
    }
}

fn eligible(event: &Event) -> bool {
    match event {
        Event::Key { .. } | Event::Button { .. } => true,
        Event::ButtonAt { x, y, .. } => (0.0..1.0).contains(x) && (0.0..1.0).contains(y),
        Event::PointerBy { dx: x, dy: y } | Event::PointerTo { x, y } => x.is_finite() && y.is_finite(),
        _ => false,
    }
}

// An eligible absolute position can always appear in history. Only a
// negotiated, tracked desktop move may trigger a packet of its own.
fn can_end_window(event: &Event, absolute: bool) -> bool {
    absolute || !matches!(event, Event::PointerTo { .. })
}

#[derive(Default)]
pub(crate) struct Sender {
    next: u64,
    history: VecDeque<Event>,
}

impl Sender {
    /// One-based stream position, including records that did not have a preview.
    pub(crate) fn position(&self) -> u64 { self.next }

    /// Called exactly once per stream record, under the same lock as its enqueue.
    pub(crate) fn record(&mut self, event: &Event, preview_absolute: bool) -> Option<Vec<u8>> {
        self.next += 1;
        if !eligible(event) {
            self.history.clear();
            return None;
        }
        if self.history.len() == WINDOW {
            self.history.pop_front();
        }
        self.history.push_back(event.clone());
        if !can_end_window(event, preview_absolute) {
            return None;
        }
        let first = self.next - self.history.len() as u64;
        let mut bytes = Vec::with_capacity(MAX_PACKET);
        bytes.extend_from_slice(&[media::KIND_INPUT, media::INPUT_SUB_PREVIEW]);
        bytes.extend_from_slice(&first.to_le_bytes());
        for item in &self.history {
            item.write(&mut bytes);
        }
        Some(bytes)
    }
}

#[derive(Default)]
pub(crate) struct Receiver {
    read: u64,
    delivered: u64,
}

impl Receiver {
    pub(crate) fn position(&self) -> u64 { self.delivered }

    /// A skipped or disallowed record still consumes its position. Never replay it
    /// after a permission change, even if a subsequent datagram carries it again.
    pub(crate) fn stream(&mut self) -> bool {
        self.read += 1;
        if self.read <= self.delivered {
            return false;
        }
        self.delivered = self.read;
        true
    }

    /// The caller serializes both paths through the send to the handler. No queue
    /// for holes: the stream or a later window will cover the missing prefix.
    pub(crate) fn datagram(&mut self, bytes: &[u8], absolute: bool, button_at: bool, mut emit: impl FnMut(Event, u64)) {
        if !(HEADER + 3..=MAX_PACKET).contains(&bytes.len()) || bytes[..2] != [media::KIND_INPUT, media::INPUT_SUB_PREVIEW] {
            return;
        }
        let first = u64::from_le_bytes(bytes[2..10].try_into().unwrap());
        if first > self.delivered || self.delivered - first >= WINDOW as u64 {
            return;
        }
        // Validate the entire window before dispatching any of it.
        let mut events = Vec::with_capacity(WINDOW);
        let mut rest = &bytes[HEADER..];
        while !rest.is_empty() {
            if events.len() == WINDOW {
                return;
            }
            let Ok(Some((event, used))) = Event::parse(rest) else {
                return;
            };
            if !eligible(&event) || (matches!(event, Event::ButtonAt { .. }) && !(absolute && button_at)) {
                return;
            }
            events.push(event);
            rest = &rest[used..];
        }
        if !events.last().is_some_and(|e| can_end_window(e, absolute)) || first + events.len() as u64 > self.read + MAX_LEAD {
            return;
        }
        for event in events.into_iter().skip((self.delivered - first) as usize) {
            self.delivered += 1;
            emit(event, self.delivered);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Button;

    #[test]
    fn old_viewers_keep_plain_positions_and_clicks_are_optional() {
        use InputMode::*;
        let f = ["input".to_string(), "cursor".to_string()];
        assert_eq!(Clicks.negotiate(&f, false, false, false), Legacy);
        assert_eq!(Clicks.negotiate(&f, true, false, false), Ordered);
        assert_eq!(Clicks.negotiate(&f, false, true, false), Motion);
        assert_eq!(Clicks.negotiate(&f, false, false, true), Clicks);
        assert_eq!(Motion.negotiate(&f, true, true, true), Motion);
        assert_eq!(Clicks.negotiate(&f[1..], true, true, true), Legacy);
    }

    const DOWN: Event = Event::Key { usage: 4, down: true };
    const UP: Event = Event::Key { usage: 4, down: false };
    const CLICK: Event = Event::Button {
        button: Button::Left,
        down: true,
    };

    #[test]
    fn button_at_recovers_a_lost_press_and_deduplicates_both_copies() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let down = Event::ButtonAt { x: 0.25, y: 0.5, button: Button::Left, down: true };
        let up = Event::ButtonAt { x: 0.75, y: 0.5, button: Button::Left, down: false };
        let press = tx.record(&down, false).unwrap();
        assert_eq!(press.len(), HEADER + 11);
        assert_eq!(tx.position(), 1);
        let release = tx.record(&up, false).unwrap();
        let mut got = vec![];
        rx.datagram(&release, true, true, |e, id| got.push((e, id)));
        assert_eq!(got, [(down, 1), (up, 2)]);
        rx.datagram(&press, true, true, |_, _| panic!("late press replayed"));
        assert!(!rx.stream());
        assert!(!rx.stream());
        assert!(rx.stream());
    }

    #[test]
    fn button_at_checks_the_whole_window_including_history() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let press = Event::ButtonAt { x: 0.25, y: 0.5, button: Button::Back, down: true };
        tx.record(&DOWN, false);
        tx.record(&press, false);
        let packet = tx.record(&UP, false).unwrap();
        for (absolute, enabled) in [(true, false), (false, true), (false, false)] {
            rx.datagram(&packet, absolute, enabled, |_, _| panic!("unnegotiated history"));
        }
        let mut invalid = packet.clone();
        invalid[HEADER + 4 + 10] = 2;
        rx.datagram(&invalid, true, true, |_, _| panic!("invalid history"));
        assert_eq!(rx.position(), 0);
        assert!(rx.stream());
        assert!(rx.stream());
        rx.datagram(&packet, true, true, |e, id| assert_eq!((e, id), (UP, 3)));
        assert!(!rx.stream());
    }

    #[test]
    fn a_full_window_of_button_at_fits() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let mut packet = vec![];
        for i in 0..WINDOW {
            let event = Event::ButtonAt { x: 0.25, y: 0.5, button: Button::Right, down: i % 2 == 0 };
            packet = tx.record(&event, false).unwrap();
        }
        assert_eq!(packet.len(), MAX_PACKET);
        rx.datagram(&packet, true, true, |_, _| {});
        assert_eq!(rx.position(), WINDOW as u64);
    }

    #[test]
    fn tracked_absolute_preview_and_stream_share_one_sequence() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let a = Event::PointerTo { x: 0.25, y: 0.5 };
        let b = Event::PointerTo { x: 0.75, y: 0.5 };
        let first = tx.record(&a, true).unwrap();
        let second = tx.record(&b, true).unwrap();
        let mut got = vec![];
        rx.datagram(&first, true, false, |e, id| got.push((e, id)));
        assert_eq!(got, [(a, 1)]);
        assert!(!rx.stream());
        assert!(rx.stream());
        assert_eq!(rx.position(), 2);
        rx.datagram(&second, true, false, |_, _| panic!("late move replayed"));
        let third = tx.record(&b, true).unwrap();
        rx.datagram(&third, true, false, |e, id| got.push((e, id)));
        assert_eq!(got[1..], [(b, 3)]);
        assert!(!rx.stream());
    }

    #[test]
    fn absolute_tail_requires_opt_in_but_history_does_not() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let pos = Event::PointerTo { x: 0.25, y: 0.5 };
        assert!(tx.record(&pos, false).is_none());
        let packet = tx.record(&pos, true).unwrap();
        rx.datagram(&packet, false, false, |_, _| panic!("unnegotiated absolute preview"));
        let click = tx.record(&CLICK, false).unwrap();
        let mut got = vec![];
        rx.datagram(&click, false, false, |e, _| got.push(e));
        assert_eq!(got, [pos.clone(), pos, CLICK]);
    }

    #[test]
    fn release_preview_recovers_both_absolute_pairs_after_a_partial_stream() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let events = [
            Event::PointerTo { x: 0.25, y: 0.5 }, CLICK,
            Event::PointerTo { x: 0.75, y: 0.5 }, Event::Button { button: Button::Left, down: false },
        ];
        let packets: Vec<_> = events.iter().filter_map(|event| tx.record(event, false)).collect();
        assert_eq!(packets.len(), 2);
        assert!(rx.stream());
        let mut got = vec![events[0].clone()];
        rx.datagram(&packets[1], true, false, |event, id| {
            got.push(event);
            assert_eq!(id, got.len() as u64);
        });
        assert_eq!(got, events);
        rx.datagram(&packets[0], true, false, |_, _| panic!("late press replayed"));
        for _ in 1..events.len() {
            assert!(!rx.stream());
        }
    }

    #[test]
    fn reversal_preserves_position_at_click_even_if_only_the_last_datagram_arrives() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let mut position = 0.0;
        let mut clicks = vec![];
        let mut packet = vec![];
        for event in [Event::PointerBy { dx: 8., dy: 0. }, CLICK, Event::PointerBy { dx: -8., dy: 0. }] {
            packet = tx.record(&event, false).unwrap();
        }
        rx.datagram(&packet, false, false, |event, _| match event {
            Event::PointerBy { dx, .. } => position += dx,
            Event::Button { down: true, .. } => clicks.push(position),
            _ => panic!("unexpected event"),
        });
        assert_eq!(clicks, [8.]);
        assert_eq!(position, 0.);
        for _ in 0..3 {
            assert!(!rx.stream());
        }
    }

    #[test]
    fn lost_down_recovered_by_up_and_real_repeats_preserved() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let mut got = vec![];
        let sequence = [DOWN, DOWN, UP, Event::PointerTo { x: 0.3, y: 0.6 }, CLICK];
        let packets: Vec<_> = sequence.iter().filter_map(|e| tx.record(e, false)).collect();
        for index in [2, 1, 3, 3, 0] {
            rx.datagram(&packets[index], false, false, |e, _| got.push(e));
        }
        assert_eq!(got, sequence);
        for _ in sequence {
            assert!(!rx.stream());
        }
        assert!(rx.stream());
    }

    #[test]
    fn barriers_force_the_stream() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        for e in [DOWN, Event::Display(1), Event::Text("input".into())] {
            tx.record(&e, false);
        }
        let packet = tx.record(&CLICK, false).unwrap();
        rx.datagram(&packet, false, false, |_, _| panic!("jumped over a gap"));
        for _ in 0..3 {
            assert!(rx.stream());
        }
        assert!(rx.stream());
        rx.datagram(&packet, false, false, |_, _| panic!("stream already delivered"));
    }

    #[test]
    fn denied_stream_record_and_bad_windows_are_not_replayed() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        tx.record(&DOWN, false);
        assert!(rx.stream()); // consumed while view-only
        let up = tx.record(&UP, false).unwrap();
        for n in 0..up.len() {
            rx.datagram(&up[..n], false, false, |_, _| panic!("unexpected prefix"));
        }
        for tail in [vec![3, 9, 1], vec![7, 0, 0], vec![8, 1], vec![5]] {
            let mut invalid = up.clone();
            invalid.extend(tail);
            rx.datagram(&invalid, false, false, |_, _| panic!("partially accepted invalid packet"));
        }
        let mut emitted = Vec::new();
        rx.datagram(&up, false, false, |e, _| emitted.push(e));
        assert_eq!(emitted, [UP]);
    }

    #[test]
    fn caps_lead_and_falls_back_after_a_gap_larger_than_history() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let mut count = 0;
        for _ in 0..MAX_LEAD + WINDOW as u64 + 1 {
            let packet = tx.record(&DOWN, false).unwrap();
            rx.datagram(&packet, false, false, |_, _| count += 1);
        }
        assert_eq!(count, MAX_LEAD);
        for _ in 0..MAX_LEAD {
            assert!(!rx.stream());
        }
        let packet = tx.record(&UP, false).unwrap();
        rx.datagram(&packet, false, false, |_, _| panic!("skipped lost presses"));
        for _ in 0..WINDOW + 2 {
            assert!(rx.stream());
        }
    }
}
