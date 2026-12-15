//! What travels beside the picture: sound and microphone packets (one datagram each), the
//! device's camera (cut into fragments like the picture), and blobs (clipboard contents and
//! files, each on a stream of its own).

use serde::{Deserialize, Serialize};

use crate::Error;

/// Host to client: the desktop's sound.
pub const KIND_SOUND: u8 = 3;
/// Client to host: the device's microphone.
pub const KIND_MIC: u8 = 4;
/// Client to host: the device's camera, in the picture's fragment layout (`video::Fragment`),
/// its epoch counting the times the camera was switched on.
pub const KIND_CAMERA: u8 = 5;
/// Client to host: low-latency loss-tolerant gaming input (cumulative relative mouse movement
/// and continuous analog gamepad states), avoiding reliable-stream head-of-line blocking on Wi-Fi.
/// Datagram kinds across `video.rs` and `media.rs`: 1 video, 2 cursor, 3 sound, 4 mic, 5 camera,
/// 6 video2, 7 parity, 8 input, 9 rumble, 10 frame timing.
pub const KIND_INPUT: u8 = 8;
/// Host to client: game controller vibration intensities (`Rumble`), one 4-byte datagram on change.
pub const KIND_RUMBLE: u8 = 9;

const INPUT_SUB_POINTER_BY: u8 = 1;
const INPUT_SUB_GAMEPAD: u8 = 2;
/// Redundant stream events, negotiated separately as input_preview_v1.
pub const INPUT_SUB_PREVIEW: u8 = 3;

/// True when `seq` is strictly newer than `last` in wrapping 32-bit sequence space.
pub fn seq_is_newer(seq: u32, last: Option<u32>) -> bool {
    match last {
        None => true,
        Some(prev) => (seq.wrapping_sub(prev) as i32) > 0,
    }
}

/// One client-to-host low-latency input datagram (`KIND_INPUT`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputDatagram {
    /// Cumulative relative pointer displacement on `display` in fixed-point 1/256-pixel units.
    /// Carrying cumulative totals means a dropped datagram on Wi-Fi is recovered automatically by
    /// the next datagram with zero lost movement and zero head-of-line stall.
    PointerBy { display: u8, seq: u32, cum_dx_q8: i64, cum_dy_q8: i64 },
    /// Full state of a game controller (used for high-rate analog stick/trigger updates when
    /// discrete buttons and connection flags did not change).
    Gamepad {
        pad: u8,
        flags: u8,
        seq: u32,
        buttons: u16,
        left_trigger: f32,
        right_trigger: f32,
        left_x: f32,
        left_y: f32,
        right_x: f32,
        right_y: f32,
    },
}

impl InputDatagram {
    pub const POINTER_BY_LEN: usize = 24;
    pub const GAMEPAD_LEN: usize = 36;

    pub fn write(&self) -> Vec<u8> {
        match *self {
            InputDatagram::PointerBy { display, seq, cum_dx_q8, cum_dy_q8 } => {
                let mut d = Vec::with_capacity(Self::POINTER_BY_LEN);
                d.extend_from_slice(&[KIND_INPUT, INPUT_SUB_POINTER_BY, display, 0]);
                d.extend_from_slice(&seq.to_le_bytes());
                d.extend_from_slice(&cum_dx_q8.to_le_bytes());
                d.extend_from_slice(&cum_dy_q8.to_le_bytes());
                d
            }
            InputDatagram::Gamepad { pad, flags, seq, buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } => {
                let mut d = Vec::with_capacity(Self::GAMEPAD_LEN);
                d.extend_from_slice(&[KIND_INPUT, INPUT_SUB_GAMEPAD, pad, flags]);
                d.extend_from_slice(&seq.to_le_bytes());
                d.extend_from_slice(&buttons.to_le_bytes());
                d.extend_from_slice(&[0, 0]);
                for v in [left_trigger, right_trigger, left_x, left_y, right_x, right_y] {
                    d.extend_from_slice(&v.to_le_bytes());
                }
                d
            }
        }
    }

    pub fn parse(d: &[u8]) -> Result<Self, Error> {
        if d.len() < 4 || d[0] != KIND_INPUT {
            return Err(Error::Truncated("input datagram"));
        }
        match d[1] {
            INPUT_SUB_POINTER_BY => {
                if d.len() < Self::POINTER_BY_LEN {
                    return Err(Error::Truncated("pointer_by datagram"));
                }
                Ok(InputDatagram::PointerBy {
                    display: d[2],
                    seq: u32::from_le_bytes(d[4..8].try_into().unwrap()),
                    cum_dx_q8: i64::from_le_bytes(d[8..16].try_into().unwrap()),
                    cum_dy_q8: i64::from_le_bytes(d[16..24].try_into().unwrap()),
                })
            }
            INPUT_SUB_GAMEPAD => {
                if d.len() < Self::GAMEPAD_LEN {
                    return Err(Error::Truncated("gamepad datagram"));
                }
                let f = |i: usize| f32::from_le_bytes(d[i..i + 4].try_into().unwrap());
                Ok(InputDatagram::Gamepad {
                    pad: d[2],
                    flags: d[3],
                    seq: u32::from_le_bytes(d[4..8].try_into().unwrap()),
                    buttons: u16::from_le_bytes(d[8..10].try_into().unwrap()),
                    left_trigger: f(12),
                    right_trigger: f(16),
                    left_x: f(20),
                    left_y: f(24),
                    right_x: f(28),
                    right_y: f(32),
                })
            }
            other => Err(Error::Unknown("input datagram subtype", other as u32)),
        }
    }
}

/// Host-to-client vibration feedback for one virtual game controller (`KIND_RUMBLE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rumble {
    pub pad: u8,
    pub large: u8,
    pub small: u8,
}

impl Rumble {
    pub const LEN: usize = 4;

    pub fn write(&self) -> [u8; Self::LEN] {
        [KIND_RUMBLE, self.pad, self.large, self.small]
    }

    pub fn parse(d: &[u8]) -> Result<Self, Error> {
        if d.len() < Self::LEN || d[0] != KIND_RUMBLE {
            return Err(Error::Truncated("rumble datagram"));
        }
        Ok(Self { pad: d[1], large: d[2], small: d[3] })
    }
}

/// One packet of sound: a datagram of kind [`KIND_SOUND`] or [`KIND_MIC`].
///
/// ```text
/// u8   kind
/// u8   flags      bit 0: the first packet after a pause (the sender stops while there is
///                 nothing but silence): start the playout buffer afresh
/// u16  0
/// u32  seq        counts up by one per packet
/// u64  time_us    when it was captured, on the sender's session clock
/// ...  payload    one encoded packet (Opus)
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub kind: u8,
    pub start: bool,
    pub seq: u32,
    pub time_us: u64,
    pub data: Vec<u8>,
}

impl Packet {
    pub const HEADER: usize = 16;

    pub fn write(&self) -> Vec<u8> {
        let mut d = Vec::with_capacity(Self::HEADER + self.data.len());
        d.push(self.kind);
        d.push(self.start as u8);
        d.extend_from_slice(&[0, 0]);
        d.extend_from_slice(&self.seq.to_le_bytes());
        d.extend_from_slice(&self.time_us.to_le_bytes());
        d.extend_from_slice(&self.data);
        d
    }

    pub fn parse(d: &[u8]) -> Result<Self, Error> {
        if d.len() < Self::HEADER {
            return Err(Error::Truncated("sound datagram"));
        }
        Ok(Self {
            kind: d[0],
            start: d[1] & 1 != 0,
            seq: u32::from_le_bytes(d[4..8].try_into().unwrap()),
            time_us: u64::from_le_bytes(d[8..16].try_into().unwrap()),
            data: d[Self::HEADER..].to_vec(),
        })
    }
}

/// A blob is a one-way stream, opened by whichever side has something to send, that starts
/// with a kind byte, then a `u32` length and that many bytes of JSON (the header), then the
/// content to the end of the stream. A stream that is reset was given up by its sender.
///
/// The first byte also tells a blob from the client's input stream, which begins with an input
/// event's type (below 0x40).
pub const BLOB_CLIPBOARD: u8 = 0x40;
pub const BLOB_FILE: u8 = 0x41;
/// The first byte of every blob is at least this.
pub const BLOB_FIRST: u8 = 0x40;
/// The longest header taken.
pub const BLOB_HEADER_LIMIT: usize = 64 * 1024;
/// The largest clipboard content sent or taken.
pub const CLIPBOARD_LIMIT: u64 = 8 << 20;

/// The header of a clipboard blob: what was copied on the sending side, in one representation
/// (text if there is any, else an image).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardHeader {
    /// Counts up on the sending side; a blob with a lower number than the last taken is stale.
    pub seq: u32,
    /// `text/plain;charset=utf-8` or `image/png`.
    #[serde(rename = "type")]
    pub mime: String,
    pub size: u64,
}

/// The header of a file blob. The receiver decides where the file goes, never the sender, and
/// answers with `file_result` when it is done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHeader {
    /// The sender's number for this transfer.
    pub id: u32,
    /// The file's name, with no folder. The receiver cleans it up all the same.
    pub name: String,
    pub size: u64,
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// A file name that is safe to create in a folder of the receiver's choosing: no path, no
/// leading dots, no trailing dots/spaces, no control/BiDi/Windows-illegal characters, no Windows
/// reserved device names, not empty, and not absurdly long.
pub fn safe_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c) && !matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).trim();
    let mut out: String = cleaned.chars().take(200).collect();
    let trimmed = out.trim_end_matches(['.', ' ']);
    if trimmed.len() != out.len() {
        out = trimmed.to_owned();
    }
    if out.is_empty() {
        return "file".into();
    }
    if is_windows_reserved(&out) {
        out.insert(0, '_');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_round_trip() {
        let p = Packet { kind: KIND_SOUND, start: true, seq: 7, time_us: 123_456_789, data: vec![1, 2, 3] };
        let d = p.write();
        assert_eq!(d.len(), Packet::HEADER + 3);
        assert_eq!(Packet::parse(&d).unwrap(), p);
        assert!(Packet::parse(&d[..10]).is_err());
    }

    #[test]
    fn headers_are_plain_json() {
        let h = ClipboardHeader { seq: 3, mime: "text/plain;charset=utf-8".into(), size: 5 };
        assert_eq!(serde_json::to_string(&h).unwrap(), r#"{"seq":3,"type":"text/plain;charset=utf-8","size":5}"#);
        let f: FileHeader = serde_json::from_str(r#"{"id":1,"name":"a.txt","size":9,"later":true}"#).unwrap();
        assert_eq!(f, FileHeader { id: 1, name: "a.txt".into(), size: 9 });
    }

    #[test]
    fn input_datagrams_round_trip_and_order() {
        let p = InputDatagram::PointerBy { display: 0, seq: 42, cum_dx_q8: -512, cum_dy_q8: 1024 };
        let bytes = p.write();
        assert_eq!(bytes.len(), InputDatagram::POINTER_BY_LEN);
        assert_eq!(InputDatagram::parse(&bytes).unwrap(), p);
        assert!(InputDatagram::parse(&bytes[..10]).is_err());

        let g = InputDatagram::Gamepad {
            pad: 1,
            flags: 1,
            seq: 99,
            buttons: 0x1001,
            left_trigger: 0.25,
            right_trigger: 0.75,
            left_x: -0.5,
            left_y: 0.5,
            right_x: 1.0,
            right_y: -1.0,
        };
        let gbytes = g.write();
        assert_eq!(gbytes.len(), InputDatagram::GAMEPAD_LEN);
        assert_eq!(InputDatagram::parse(&gbytes).unwrap(), g);
        assert!(InputDatagram::parse(&gbytes[..20]).is_err());

        assert!(seq_is_newer(0, None));
        assert!(seq_is_newer(1, Some(0)));
        assert!(!seq_is_newer(0, Some(0)));
        assert!(!seq_is_newer(0, Some(1)));
        assert!(seq_is_newer(0, Some(u32::MAX)));
        assert!(!seq_is_newer(u32::MAX, Some(0)));
    }

    #[test]
    fn rumble_datagrams_round_trip() {
        let r = Rumble { pad: 2, large: 200, small: 85 };
        let rbytes = r.write();
        assert_eq!(rbytes.len(), Rumble::LEN);
        assert_eq!(Rumble::parse(&rbytes).unwrap(), r);
        assert!(Rumble::parse(&rbytes[..3]).is_err());
    }

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("C:\\Users\\x\\report.pdf"), "report.pdf");
        assert_eq!(safe_file_name(".bashrc"), "bashrc");
        assert_eq!(safe_file_name("a\nb\u{7}.txt"), "ab.txt");
        assert_eq!(safe_file_name("///"), "file");
        assert_eq!(safe_file_name(""), "file");
        assert_eq!(safe_file_name(&"x".repeat(500)).len(), 200);
        assert_eq!(safe_file_name("CON"), "_CON");
        assert_eq!(safe_file_name("nul.txt"), "_nul.txt");
        assert_eq!(safe_file_name("com1.log"), "_com1.log");
        assert_eq!(safe_file_name("a<b:c>d\"e|f?g*h.txt."), "abcdefgh.txt");
        assert_eq!(safe_file_name("inv\u{202E}gpj.exe"), "invgpj.exe");
    }
}
