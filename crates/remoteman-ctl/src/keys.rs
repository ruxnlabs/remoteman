//! USB HID keyboard usage (page 7) lookup for key names and hex codes.

use anyhow::{Result, bail};

/// Maps a key name (e.g. `"enter"`, `"ctrl"`, `"a"`, `"f5"`) or `"0xHH"` hex code to a USB HID usage.
pub fn parse_key(name: &str) -> Result<u16> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("empty key name");
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u16::from_str_radix(hex, 16)
            .map_err(|_| anyhow::anyhow!("invalid hex key code '{trimmed}'"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.len() == 1 {
        let ch = lower.as_bytes()[0];
        if let Some(usage) = single_char_usage(ch) {
            return Ok(usage);
        }
    }
    let usage = match lower.as_str() {
        "enter" | "return" => 0x28,
        "esc" | "escape" => 0x29,
        "backspace" | "bksp" => 0x2A,
        "tab" => 0x2B,
        "space" | "spacebar" => 0x2C,
        "caps_lock" | "capslock" | "caps" => 0x39,
        "f1" => 0x3A,
        "f2" => 0x3B,
        "f3" => 0x3C,
        "f4" => 0x3D,
        "f5" => 0x3E,
        "f6" => 0x3F,
        "f7" => 0x40,
        "f8" => 0x41,
        "f9" => 0x42,
        "f10" => 0x43,
        "f11" => 0x44,
        "f12" => 0x45,
        "print_screen" | "printscreen" | "prtsc" => 0x46,
        "scroll_lock" | "scrolllock" => 0x47,
        "pause" => 0x48,
        "insert" | "ins" => 0x49,
        "home" => 0x4A,
        "page_up" | "pageup" | "pgup" => 0x4B,
        "delete" | "del" => 0x4C,
        "end" => 0x4D,
        "page_down" | "pagedown" | "pgdn" => 0x4E,
        "right" | "arrow_right" => 0x4F,
        "left" | "arrow_left" => 0x50,
        "down" | "arrow_down" => 0x51,
        "up" | "arrow_up" => 0x52,
        "num_lock" | "numlock" => 0x53,
        "menu" | "context_menu" => 0x65,
        "f13" => 0x68,
        "f14" => 0x69,
        "f15" => 0x6A,
        "f16" => 0x6B,
        "f17" => 0x6C,
        "f18" => 0x6D,
        "f19" => 0x6E,
        "f20" => 0x6F,
        "f21" => 0x70,
        "f22" => 0x71,
        "f23" => 0x72,
        "f24" => 0x73,
        "ctrl" | "control" | "lctrl" | "left_ctrl" => 0xE0,
        "shift" | "lshift" | "left_shift" => 0xE1,
        "alt" | "option" | "lalt" | "left_alt" => 0xE2,
        "super" | "meta" | "cmd" | "command" | "win" | "lsuper" | "left_super" => 0xE3,
        "rctrl" | "right_ctrl" => 0xE4,
        "rshift" | "right_shift" => 0xE5,
        "ralt" | "right_alt" | "roption" => 0xE6,
        "rsuper" | "rmeta" | "rcmd" | "rwin" | "right_super" => 0xE7,
        _ => bail!("unknown key '{trimmed}'"),
    };
    Ok(usage)
}

fn single_char_usage(ch: u8) -> Option<u16> {
    Some(match ch {
        b'a'..=b'z' => 0x04 + (ch - b'a') as u16,
        b'1'..=b'9' => 0x1E + (ch - b'1') as u16,
        b'0' => 0x27,
        b'-' => 0x2D,
        b'=' => 0x2E,
        b'[' => 0x2F,
        b']' => 0x30,
        b'\\' => 0x31,
        b';' => 0x33,
        b'\'' => 0x34,
        b'`' => 0x35,
        b',' => 0x36,
        b'.' => 0x37,
        b'/' => 0x38,
        b' ' => 0x2C,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::parse_key;

    #[test]
    fn maps_common_and_hex_keys() {
        assert_eq!(parse_key("a").unwrap(), 0x04);
        assert_eq!(parse_key("Z").unwrap(), 0x1D);
        assert_eq!(parse_key("enter").unwrap(), 0x28);
        assert_eq!(parse_key("Super").unwrap(), 0xE3);
        assert_eq!(parse_key("0x2B").unwrap(), 0x2B);
        assert!(parse_key("not_a_real_key").is_err());
    }
}
