//! Submission and recovery for a positioned mouse button. Kept independent
//! of Win32 so short writes can be tested without touching a desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Array,
    Flags,
    Legacy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet {
    Array,
    Flags,
    Move,
    Button,
    RetryUp,
}

pub struct Outcome {
    pub positioned: bool,
    pub held: bool,
    pub fresh: bool,
}

impl Mode {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("legacy") => Self::Legacy,
            Some("flags") => Self::Flags,
            _ => Self::Array,
        }
    }

    pub fn inject(
        self,
        target: bool,
        down: bool,
        held: bool,
        mut send: impl FnMut(Packet) -> u32,
    ) -> Outcome {
        use Packet::*;
        let (positioned, accepted) = match self {
            _ if !target => (false, !down && send(Button) == 1),
            Self::Legacy => {
                let moved = send(Move) == 1;
                (moved, (moved || !down) && send(Button) == 1)
            }
            Self::Array => {
                let complete = send(Array) == 2;
                (complete, complete)
            }
            Self::Flags => {
                let complete = send(Flags) == 1;
                (complete, complete)
            }
        };
        // A short count cannot confirm the pair. Never replay a down or
        // the move. An up alone is safe to try once more.
        let accepted = accepted || (!down && send(RetryUp) == 1);
        Outcome {
            positioned,
            held: if accepted { down } else { held },
            fresh: accepted && down && !held,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, Packet::*};

    #[test]
    fn array_is_the_default_and_only_legacy_opts_out() {
        for value in [None, Some("array"), Some("unknown")] {
            assert_eq!(Mode::parse(value), Mode::Array);
        }
        assert_eq!(Mode::parse(Some("flags")), Mode::Flags);
        assert_eq!(Mode::parse(Some("legacy")), Mode::Legacy);
    }

    #[test]
    fn only_a_complete_new_down_can_be_sampled() {
        for (mode, packet, count) in [(Mode::Array, Array, 2), (Mode::Flags, Flags, 1)] {
            for taken in 0..=count {
                for held in [false, true] {
                    let mut calls = vec![];
                    let result = mode.inject(true, true, held, |p| {
                        calls.push(p);
                        taken
                    });
                    assert_eq!(calls, [packet]);
                    assert_eq!(result.positioned, taken == count);
                    assert_eq!(result.fresh, taken == count && !held);
                    assert_eq!(result.held, taken == count || held);
                }
            }
        }
    }

    #[test]
    fn retry_only_the_release_and_keep_failed_releases_for_cleanup() {
        for (mode, packet, count) in [(Mode::Array, Array, 2), (Mode::Flags, Flags, 1)] {
            for taken in 0..=count {
                for retry in [0, 1] {
                    let mut calls = vec![];
                    let result = mode.inject(true, false, true, |p| {
                        calls.push(p);
                        if p == RetryUp { retry } else { taken }
                    });
                    if taken == count {
                        assert_eq!(calls, [packet]);
                    } else {
                        assert_eq!(calls, [packet, RetryUp]);
                    }
                    assert_eq!(result.positioned, taken == count);
                    assert_eq!(result.held, taken != count && retry == 0);
                    assert!(!result.fresh);
                }
            }
        }
    }

    #[test]
    fn missing_target_or_refused_legacy_move_only_allows_up() {
        for mode in [Mode::Array, Mode::Flags, Mode::Legacy] {
            for down in [false, true] {
                let result = mode.inject(false, down, true, |p| {
                    assert!(!down);
                    assert_eq!(p, Button);
                    1
                });
                assert!(!result.positioned && !result.fresh);
                assert_eq!(result.held, down);
            }
        }
        for down in [false, true] {
            let mut calls = vec![];
            let result = Mode::Legacy.inject(true, down, true, |p| {
                calls.push(p);
                u32::from(p == Button)
            });
            assert!(!result.positioned && !result.fresh);
            assert_eq!(result.held, down);
            assert_eq!(calls, if down { vec![Move] } else { vec![Move, Button] });
        }
    }
}
