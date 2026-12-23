//! Why there is no session: the ways connecting can go wrong, sorted out from what the core says.


/// What is known of a computer before it is tried.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Online,
    Asleep,
    /// It didn't answer when it was last tried.
    Unreachable,
}

/// Why there is no session.
pub enum Problem {
    /// Nothing answered; with what was tried and what came of it.
    Unreachable(String),
    /// Known to be asleep and wakeable. Nothing can tell yet (`Features::presence`).
    Asleep,
    /// The computer doesn't trust this device, or this device has no key for it.
    NotPaired,
    /// Something else answered with another key.
    Changed,
    /// The computer answered and said no; with its reason.
    Refused(String),
    /// The computer is logging its user in (or unlocking) for this device and will take it in
    /// a moment; with what it said.
    LoggingIn(String),
    /// The computer is locked and takes its user's password to let this device in; with what
    /// it said (who the user is, or that the last password was wrong).
    Locked(String),
    /// A session that was running ended; with the reason.
    Ended(String),
}


/// Sort out the core's error text.
pub fn classify(error: &str) -> Problem {
    if error.contains("isn't the host that was paired") {
        Problem::Changed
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
        // It let this device in and then gave a reason for not going on.
        Some(words) if !shown => Problem::Refused(words.to_owned()),
        Some(words) => Problem::Ended(format!("The computer closed the connection: {words}")),
        None if reason.contains("timed out") => Problem::Ended("The computer stopped answering.".into()),
        None => Problem::Ended(reason.to_owned()),
    }
}

/// Snapshot of WAN transport, reassembly, RTT percentile, and freeze telemetry from
/// [`remoteman_core::WanStats`] for the session figures overlay and diagnostics log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WanTelemetry {
    pub rtt_p95_us: u64,
    pub rtt_jitter_us: u64,
    pub max_datagram_size: u32,
    pub repaired: u64,
    pub nack_repaired: u64,
    pub reorder_saved: u64,
    pub freeze_ms_total: u64,
}

impl WanTelemetry {
    pub fn from_wan_stats(w: &remoteman_core::WanStats) -> Self {
        Self {
            rtt_p95_us: w.rtt_p95_us,
            rtt_jitter_us: w.rtt_jitter_us,
            max_datagram_size: w.max_datagram_size,
            repaired: w.repaired,
            nack_repaired: w.nack_repaired,
            reorder_saved: w.reorder_saved,
            freeze_ms_total: w.freeze_ms_total,
        }
    }

    pub fn has_data(&self) -> bool {
        self.rtt_p95_us > 0
            || self.rtt_jitter_us > 0
            || self.max_datagram_size > 0
            || self.repaired > 0
            || self.nack_repaired > 0
            || self.reorder_saved > 0
            || self.freeze_ms_total > 0
    }

    pub fn rtt_p95_ms(&self) -> f64 {
        self.rtt_p95_us as f64 / 1000.0
    }

    pub fn rtt_jitter_ms(&self) -> f64 {
        self.rtt_jitter_us as f64 / 1000.0
    }

    /// Compact single-line WAN summary for the session figures overlay and CLI log.
    /// Returns an empty string before any WAN telemetry samples arrive.
    pub fn format_line(&self) -> String {
        if !self.has_data() {
            return String::new();
        }
        let mut parts = Vec::with_capacity(7);
        if self.rtt_p95_us > 0 {
            parts.push(format!("p95 {:.1} ms", self.rtt_p95_ms()));
        }
        if self.rtt_jitter_us > 0 || self.rtt_p95_us > 0 {
            parts.push(format!("jitter ±{:.1} ms", self.rtt_jitter_ms()));
        }
        if self.max_datagram_size > 0 {
            parts.push(format!("MTU {} B", self.max_datagram_size));
        }
        parts.push(format!("FEC {}", self.repaired));
        parts.push(format!("NACK {}", self.nack_repaired));
        parts.push(format!("reorder {}", self.reorder_saved));
        parts.push(format!("freeze {} ms", self.freeze_ms_total));
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wan_telemetry_empty_and_formatted_summary() {
        let empty = WanTelemetry::from_wan_stats(&remoteman_core::WanStats::default());
        assert!(!empty.has_data());
        assert_eq!(empty.format_line(), "");

        let stats = remoteman_core::WanStats {
            rtt_p95_us: 29_400,
            rtt_jitter_us: 2_350,
            max_datagram_size: 1200,
            repaired: 14,
            nack_repaired: 3,
            reorder_saved: 5,
            freeze_ms_total: 42,
            ..Default::default()
        };
        let tel = WanTelemetry::from_wan_stats(&stats);
        assert!(tel.has_data());
        assert!((tel.rtt_p95_ms() - 29.4).abs() < 1e-6);
        assert!((tel.rtt_jitter_ms() - 2.35).abs() < 1e-6);
        assert_eq!(
            tel.format_line(),
            "p95 29.4 ms · jitter ±2.4 ms · MTU 1200 B · FEC 14 · NACK 3 · reorder 5 · freeze 42 ms"
        );
    }
}
