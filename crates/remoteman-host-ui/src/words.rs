//! Words every host's window says the same way.

/// The host's words as a sentence: a capital first, a full stop last.
pub fn sentence(words: &str) -> String {
    let mut chars = words.trim().chars();
    let mut out: String = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    out.push_str(chars.as_str());
    if !out.is_empty() && !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// A key's fingerprint as people compare it: the first sixteen digits, in fours.
pub fn short_key(fingerprint: &str) -> String {
    let digits: Vec<char> = fingerprint.to_uppercase().chars().take(16).collect();
    digits.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// A six-digit pairing code in two threes ("123 456"); anything else as it is.
pub fn code(code: &str) -> String {
    let digits: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 6 { format!("{} {}", &digits[..3], &digits[3..]) } else { code.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences() {
        assert_eq!(sentence("failed: no network"), "Failed: no network.");
        assert_eq!(sentence("Up to date."), "Up to date.");
        assert_eq!(sentence("  "), "");
    }

    #[test]
    fn keys_and_codes() {
        assert_eq!(short_key("abcdef0123456789ffff"), "ABCD EF01 2345 6789");
        assert_eq!(short_key("abc"), "ABC");
        assert_eq!(code("123456"), "123 456");
        assert_eq!(code("123 456"), "123 456");
        assert_eq!(code("12 34"), "12 34");
    }
}
