//! An optional shortcut for the same events carried by the reliable input stream.
//! Both ends count stream records from zero. Only a contiguous prefix may run early.
use std::collections::VecDeque;

use crate::{Event, media};

pub(crate) const FEATURE: &str = "input_preview_v1";
pub(crate) const CURSOR_MOTION: &str = "cursor_motion_v1";
pub(crate) const CURSOR_CLICK: &str = "cursor_click_v1";

const HEADER: usize = 10;
const WINDOW: usize = 8;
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

fn immediate(event: &Event) -> bool {
    matches!(event, Event::Key { .. } | Event::Button { .. }) || matches!(event, Event::PointerBy { dx, dy } if dx.is_finite() && dy.is_finite())
}

fn eligible(event: &Event) -> bool {
    immediate(event) || matches!(event, Event::PointerTo { x, y } if x.is_finite() && y.is_finite())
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
    pub(crate) fn record(&mut self, event: &Event) -> Option<Vec<u8>> {
        self.next += 1;
        if !eligible(event) {
            self.history.clear();
            return None;
        }
        if self.history.len() == WINDOW {
            self.history.pop_front();
        }
        self.history.push_back(event.clone());
        if !immediate(event) {
            return None;
        }
        let first = self.next - self.history.len() as u64;
        let mut bytes = Vec::with_capacity(HEADER + WINDOW * 9);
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
    pub(crate) fn datagram(&mut self, bytes: &[u8], mut emit: impl FnMut(Event, u64)) {
        if !(HEADER + 3..=HEADER + WINDOW * 9).contains(&bytes.len()) || bytes[..2] != [media::KIND_INPUT, media::INPUT_SUB_PREVIEW] {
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
            if !eligible(&event) {
                return;
            }
            events.push(event);
            rest = &rest[used..];
        }
        if !events.last().is_some_and(immediate) || first + events.len() as u64 > self.read + MAX_LEAD {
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
    fn reversal_preserves_position_at_click_even_if_only_the_last_datagram_arrives() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let mut position = 0.0;
        let mut clicks = vec![];
        let mut packet = vec![];
        for event in [Event::PointerBy { dx: 8., dy: 0. }, CLICK, Event::PointerBy { dx: -8., dy: 0. }] {
            packet = tx.record(&event).unwrap();
        }
        rx.datagram(&packet, |event, _| match event {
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
        let packets: Vec<_> = sequence.iter().filter_map(|e| tx.record(e)).collect();
        for index in [2, 1, 3, 3, 0] {
            rx.datagram(&packets[index], |e, _| got.push(e));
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
            tx.record(&e);
        }
        let packet = tx.record(&CLICK).unwrap();
        rx.datagram(&packet, |_, _| panic!("jumped over a gap"));
        for _ in 0..3 {
            assert!(rx.stream());
        }
        assert!(rx.stream());
        rx.datagram(&packet, |_, _| panic!("stream already delivered"));
    }

    #[test]
    fn denied_stream_record_and_bad_windows_are_not_replayed() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        tx.record(&DOWN);
        assert!(rx.stream()); // consumed while view-only
        let up = tx.record(&UP).unwrap();
        for n in 0..up.len() {
            rx.datagram(&up[..n], |_, _| panic!("unexpected prefix"));
        }
        for tail in [vec![3, 9, 1], vec![7, 0, 0], vec![8, 1], vec![5]] {
            let mut invalid = up.clone();
            invalid.extend(tail);
            rx.datagram(&invalid, |_, _| panic!("partially accepted invalid packet"));
        }
        let mut emitted = Vec::new();
        rx.datagram(&up, |e, _| emitted.push(e));
        assert_eq!(emitted, [UP]);
    }

    #[test]
    fn caps_lead_and_falls_back_after_a_gap_larger_than_history() {
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let mut count = 0;
        for _ in 0..MAX_LEAD + WINDOW as u64 + 1 {
            let packet = tx.record(&DOWN).unwrap();
            rx.datagram(&packet, |_, _| count += 1);
        }
        assert_eq!(count, MAX_LEAD);
        for _ in 0..MAX_LEAD {
            assert!(!rx.stream());
        }
        let packet = tx.record(&UP).unwrap();
        rx.datagram(&packet, |_, _| panic!("skipped lost presses"));
        for _ in 0..WINDOW + 2 {
            assert!(rx.stream());
        }
    }
}
