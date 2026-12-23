//! Why there is no session: the core's words sorted into the pages the design has for them.
//! As the Linux viewer's `status.rs`.

/// What is known of a computer before it is tried.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// Its key is advertised on this network now (`nearby.rs`).
    Online,
    /// Nothing tells it yet: one that isn't seen may be asleep or off, so a computer that
    /// didn't answer and can be woken is offered waking instead.
    Asleep,
    /// It didn't answer when it was last tried.
    Unreachable,
}

/// Why there is no session.
#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    /// Nothing answered; with what came of the attempt.
    Unreachable(String),
    /// Known to be asleep and wakeable. Nothing tells it yet (see `Reach::Asleep`).
    Asleep,
    /// The computer doesn't trust this PC, or this PC has no key for it.
    NotPaired,
    /// Something else answered with another key.
    Changed,
    /// Something answered with a key other than the one the command line gave
    /// (`remoteman connect --expect`).
    Unexpected,
    /// The computer answered and said no; with its reason.
    Refused(String),
    /// The computer is logging its user in (or unlocking) for this PC and will take it in a
    /// moment; with what it said.
    LoggingIn(String),
    /// The computer is locked and takes its user's password to let this PC in; with what it
    /// said (who the user is, or that the last password was wrong).
    Locked(String),
    /// A session that was running ended; with the reason.
    Ended(String),
}

/// How many times a computer that says it is logging in is tried again, three seconds apart,
/// before the person is asked.
pub const LOGGING_IN_TRIES: u32 = 10;

/// Sort out the core's error text.
pub fn classify(error: &str) -> Problem {
    if error.contains("isn't the host that was paired") {
        Problem::Changed
    } else if error.contains("isn't the host that was expected") {
        Problem::Unexpected
    } else if error.contains("isn't paired") || error.contains("the host refused: not_paired") {
        Problem::NotPaired
    } else if let Some((_, said)) = error.split_once("the host refused: logging_in: ") {
        Problem::LoggingIn(said.to_owned())
    } else if let Some((_, said)) = error.split_once("the host refused: locked: ") {
        Problem::Locked(said.to_owned())
    } else if let Some((_, said)) = error.split_once("the host refused: ") {
        // `code: message`; the message is the part for people.
        Problem::Refused(said.split_once(": ").map_or(said, |(_, m)| m).to_owned())
    } else if error.contains("timed out") {
        Problem::Unreachable("No answer after 10 seconds".into())
    } else if error.starts_with("look up") || error.contains("no such host") {
        Problem::Unreachable("No computer was found by that name".into())
    } else {
        Problem::Unreachable(error.to_owned())
    }
}

/// Sort out why a session ended. `shown`: it had shown a picture by then.
pub fn ended(reason: &str, shown: bool) -> Problem {
    // The computer closed after too many wrong codes, or never got one: its words, as they are.
    if let Some(words) = reason.strip_prefix("second_factor: ") {
        return Problem::Refused(words.to_owned());
    }
    if !shown {
        if let Some(words) = reason.strip_prefix("logging_in: ").or_else(|| reason.strip_prefix("logging in: ")) {
            return Problem::LoggingIn(words.to_owned());
        }
        if let Some(words) = reason.strip_prefix("locked: ") {
            return Problem::Locked(words.to_owned());
        }
    }
    // CLOSE_REVOKED (code 3): this device's pairing was revoked on the host.
    if reason.contains(" (code 3)") {
        return Problem::NotPaired;
    }
    // What the computer said as it closed: `closed by peer: WORDS (code N)`.
    let said = reason.split_once("closed by peer: ").map(|(_, m)| m.rsplit_once(" (code ").map_or(m, |(m, _)| m));
    match said {
        Some("bye") | Some("done") => Problem::Ended("The computer closed the connection.".into()),
        // It is getting its user's session ready: try again shortly.
        Some(words) if !shown && (words.starts_with("logging in: ") || words.starts_with("logging_in: ")) => {
            let msg = words.strip_prefix("logging in: ").or_else(|| words.strip_prefix("logging_in: ")).unwrap_or(words);
            Problem::LoggingIn(msg.to_owned())
        }
        // It is locked, and takes its user's password with the next try.
        Some(words) if !shown && words.starts_with("locked: ") => Problem::Locked(words["locked: ".len()..].to_owned()),
        // It let this PC in and then gave a reason for not going on.
        Some(words) if !shown => Problem::Refused(words.to_owned()),
        Some(words) => Problem::Ended(format!("The computer closed the connection: {words}")),
        None if reason.contains("timed out") => Problem::Ended("The computer stopped answering.".into()),
        None => Problem::Ended(reason.to_owned()),
    }
}

/// Combined WAN transport (`Client::wan_stats`) and audio jitter (`JitterBuffer::stats`)
/// telemetry surfaced in the session status overlay, logs, and engine JSON.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Telemetry {
    pub rtt_p95_us: u64,
    pub rtt_jitter_us: u64,
    pub max_datagram_size: u32,
    pub repaired: u64,
    pub nack_repaired: u64,
    pub reorder_saved: u64,
    pub freeze_ms_total: u64,
    pub freeze_ms_max: u64,
    pub audio_red_recovered: u64,
    pub audio_concealed: u64,
    pub audio_target_depth_frames: u32,
    pub audio_jitter_us: u64,
    pub audio_rate_ppm: i32,
    pub audio_active: bool,
}

impl Telemetry {
    pub fn from_stats(wan: remoteman_core::WanStats, audio: Option<remoteman_audio::JitterStats>) -> Self {
        let (audio_active, a) = match audio {
            Some(s) => (true, s),
            None => (false, remoteman_audio::JitterStats::default()),
        };
        Self {
            rtt_p95_us: wan.rtt_p95_us,
            rtt_jitter_us: wan.rtt_jitter_us,
            max_datagram_size: wan.max_datagram_size,
            repaired: wan.repaired,
            nack_repaired: wan.nack_repaired,
            reorder_saved: wan.reorder_saved,
            freeze_ms_total: wan.freeze_ms_total,
            freeze_ms_max: wan.freeze_ms_max,
            audio_red_recovered: a.red_recovered,
            audio_concealed: a.concealed,
            audio_target_depth_frames: a.target_depth_frames,
            audio_jitter_us: a.jitter_us,
            audio_rate_ppm: a.rate_ppm,
            audio_active,
        }
    }

    pub fn rtt_p95_ms(&self) -> f64 {
        self.rtt_p95_us as f64 / 1000.0
    }

    pub fn jitter_ms(&self) -> f64 {
        self.rtt_jitter_us as f64 / 1000.0
    }

    pub fn audio_target_depth_ms(&self) -> u32 {
        self.audio_target_depth_frames * 10
    }

    pub fn wan_summary(&self) -> String {
        format!(
            "p95 {:.1} ms, jitter {:.1} ms, mtu {} B, fec {}, nack {}, ooo {}, freeze {} ms (max {} ms)",
            self.rtt_p95_ms(),
            self.jitter_ms(),
            self.max_datagram_size,
            self.repaired,
            self.nack_repaired,
            self.reorder_saved,
            self.freeze_ms_total,
            self.freeze_ms_max,
        )
    }

    pub fn audio_summary(&self) -> String {
        if !self.audio_active {
            return "–".to_owned();
        }
        format!(
            "{} ms · RED {} · PLC {}",
            self.audio_target_depth_ms(),
            self.audio_red_recovered,
            self.audio_concealed,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_combines_wan_and_audio_jitter_stats() {
        let wan = remoteman_core::WanStats {
            repaired: 12,
            reorder_saved: 4,
            max_datagram_size: 1200,
            rtt_p95_us: 24_500,
            rtt_jitter_us: 1_800,
            freeze_ms_total: 42,
            freeze_ms_max: 18,
            nack_repaired: 3,
            ..Default::default()
        };
        let audio = remoteman_audio::JitterStats {
            red_recovered: 7,
            concealed: 1,
            target_depth_frames: 3,
            jitter_us: 2_400,
            rate_ppm: -350,
            ..Default::default()
        };
        let t = Telemetry::from_stats(wan, Some(audio));
        assert!((t.rtt_p95_ms() - 24.5).abs() < 1e-6);
        assert!((t.jitter_ms() - 1.8).abs() < 1e-6);
        assert_eq!(t.max_datagram_size, 1200);
        assert_eq!(t.repaired, 12);
        assert_eq!(t.nack_repaired, 3);
        assert_eq!(t.reorder_saved, 4);
        assert_eq!(t.freeze_ms_total, 42);
        assert_eq!(t.audio_target_depth_ms(), 30);
        assert_eq!(t.audio_summary(), "30 ms · RED 7 · PLC 1");
        assert!(t.wan_summary().contains("p95 24.5 ms"));
        assert!(t.wan_summary().contains("nack 3"));

        let off = Telemetry::from_stats(wan, None);
        assert!(!off.audio_active);
        assert_eq!(off.audio_summary(), "–");
    }

    #[test]
    fn a_key_other_than_the_one_given_isnt_a_changed_computer() {
        // As the core says them (remoteman-core's `Client::start` and the transport's check).
        let expected = format!("172.29.1.2:7791 isn't the host that was expected: its certificate's fingerprint isn't {}", "ab".repeat(32));
        assert_eq!(classify(&expected), Problem::Unexpected);
        let paired = "connect: aborted by peer: the cryptographic handshake failed: error 42: this isn't the host that was paired";
        assert_eq!(classify(paired), Problem::Changed);
    }
}
