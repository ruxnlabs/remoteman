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
