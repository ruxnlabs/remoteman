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
/// 6 video2, 7 parity, 8 input, 9 rumble, 10 frame timing, 11 interleaved parity, 12 lost,
/// 13 vsync, 14 feedback, 15 nack.
pub const KIND_INPUT: u8 = 8;
/// Host to client: game controller vibration intensities (`Rumble`), one 4-byte datagram on change.
pub const KIND_RUMBLE: u8 = 9;
/// Client to host: unreliable loss report (`LostDatagram`), avoiding control-stream HoL blocking.
pub const KIND_LOST: u8 = 12;
/// Client to host: display Vsync-phase feedback (`VsyncDatagram`) for host capture-phase locking.
pub const KIND_VSYNC: u8 = 13;
/// Client to host: periodic WAN telemetry (`FeedbackDatagram`) for adaptive FEC and pacing.
pub const KIND_FEEDBACK: u8 = 14;
/// Client to host: selective fragment NACK (`NackDatagram`) requesting targeted retransmission.
pub const KIND_NACK: u8 = 15;

/// `InputDatagram::Gamepad` / `Event::Gamepad` flag bit 0: controller is connected.
pub const GAMEPAD_FLAG_CONNECTED: u8 = 0x01;
/// `InputDatagram::Gamepad` flag bit 1: discrete button state changed on this packet
/// (callers may send button-edge datagrams redundantly so edges survive single drops).
pub const FLAG_BUTTON_EDGE: u8 = 0x02;

/// `Packet` flag bit 0: first packet after a silence pause (reset the playout buffer).
pub const FLAG_START: u8 = 0x01;
/// `Packet` flag bit 1: payload carries RED-framed redundant Opus (`pack_red`/`unpack_red`)
/// negotiated via `sound_red_v1`.
pub const FLAG_RED: u8 = 0x02;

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

    /// Build a [`Self::Gamepad`] datagram from an [`crate::input::Event::Gamepad`], optionally
    /// marking [`FLAG_BUTTON_EDGE`] when discrete buttons changed.
    pub fn from_gamepad_event(event: &crate::input::Event, seq: u32, button_edge: bool) -> Option<Self> {
        let crate::input::Event::Gamepad {
            pad,
            flags,
            buttons,
            left_trigger,
            right_trigger,
            left_x,
            left_y,
            right_x,
            right_y,
        } = *event
        else {
            return None;
        };
        let flags = if button_edge { flags | FLAG_BUTTON_EDGE } else { flags & !FLAG_BUTTON_EDGE };
        Some(Self::Gamepad {
            pad,
            flags,
            seq,
            buttons,
            left_trigger,
            right_trigger,
            left_x,
            left_y,
            right_x,
            right_y,
        })
    }

    /// Convert a [`Self::Gamepad`] datagram back into an [`crate::input::Event::Gamepad`],
    /// stripping transport-only [`FLAG_BUTTON_EDGE`] so virtual gamepad drivers see standard flags.
    pub fn to_gamepad_event(&self) -> Option<crate::input::Event> {
        let Self::Gamepad {
            pad,
            flags,
            buttons,
            left_trigger,
            right_trigger,
            left_x,
            left_y,
            right_x,
            right_y,
            ..
        } = *self
        else {
            return None;
        };
        Some(crate::input::Event::Gamepad {
            pad,
            flags: flags & !FLAG_BUTTON_EDGE,
            buttons,
            left_trigger,
            right_trigger,
            left_x,
            left_y,
            right_x,
            right_y,
        })
    }
}

/// Client-to-host unreliable loss report (`KIND_LOST`), 16 bytes little-endian:
/// `[kind=12, 0, epoch:u16, first:u32, last:u32, seq:u32]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LostDatagram {
    pub epoch: u16,
    pub first: u32,
    pub last: u32,
    pub seq: u32,
}

impl LostDatagram {
    pub const LEN: usize = 16;

    pub fn write(&self) -> [u8; Self::LEN] {
        let mut d = [0u8; Self::LEN];
        d[0] = KIND_LOST;
        d[2..4].copy_from_slice(&self.epoch.to_le_bytes());
        d[4..8].copy_from_slice(&self.first.to_le_bytes());
        d[8..12].copy_from_slice(&self.last.to_le_bytes());
        d[12..16].copy_from_slice(&self.seq.to_le_bytes());
        d
    }

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::LEN || bytes[0] != KIND_LOST {
            return None;
        }
        let epoch = u16::from_le_bytes([bytes[2], bytes[3]]);
        let first = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let last = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let seq = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        if first > last {
            return None;
        }
        Some(Self { epoch, first, last, seq })
    }
}

/// Client-to-host Vsync-phase feedback (`KIND_VSYNC`), 20 bytes little-endian:
/// `[kind=13, 0, 0, 0, next_vsync_host_us:u64, period_us:u32, margin_us:u32]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsyncDatagram {
    pub next_vsync_host_us: u64,
    pub period_us: u32,
    pub margin_us: u32,
}

impl VsyncDatagram {
    pub const LEN: usize = 20;

    pub fn write(&self) -> [u8; Self::LEN] {
        let mut d = [0u8; Self::LEN];
        d[0] = KIND_VSYNC;
        d[4..12].copy_from_slice(&self.next_vsync_host_us.to_le_bytes());
        d[12..16].copy_from_slice(&self.period_us.to_le_bytes());
        d[16..20].copy_from_slice(&self.margin_us.to_le_bytes());
        d
    }

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::LEN || bytes[0] != KIND_VSYNC {
            return None;
        }
        Some(Self {
            next_vsync_host_us: u64::from_le_bytes(bytes[4..12].try_into().unwrap()),
            period_us: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            margin_us: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
        })
    }
}

/// Client-to-host WAN telemetry feedback (`KIND_FEEDBACK`), 20 bytes little-endian:
/// `[kind=14, 0, 0, 0, repaired_delta:u32, lost_delta:u32, reorder_saved_delta:u32, owd_jitter_us:u32]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackDatagram {
    pub repaired_delta: u32,
    pub lost_delta: u32,
    pub reorder_saved_delta: u32,
    pub owd_jitter_us: u32,
}

impl FeedbackDatagram {
    pub const LEN: usize = 20;

    pub fn write(&self) -> [u8; Self::LEN] {
        let mut d = [0u8; Self::LEN];
        d[0] = KIND_FEEDBACK;
        d[4..8].copy_from_slice(&self.repaired_delta.to_le_bytes());
        d[8..12].copy_from_slice(&self.lost_delta.to_le_bytes());
        d[12..16].copy_from_slice(&self.reorder_saved_delta.to_le_bytes());
        d[16..20].copy_from_slice(&self.owd_jitter_us.to_le_bytes());
        d
    }

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::LEN || bytes[0] != KIND_FEEDBACK {
            return None;
        }
        Some(Self {
            repaired_delta: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            lost_delta: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            reorder_saved_delta: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            owd_jitter_us: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
        })
    }
}

/// Client-to-host selective fragment NACK (`KIND_NACK`), 20 bytes little-endian:
/// `[kind=15, flags=0, epoch:u16, frame:u32, base_index:u16, frag_count:u16, missing_mask:u64]`.
///
/// Bit `i` of `missing_mask` identifies missing fragment index `base_index + i`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NackDatagram {
    pub epoch: u16,
    pub frame: u32,
    pub base_index: u16,
    pub frag_count: u16,
    pub missing_mask: u64,
}

impl NackDatagram {
    pub const LEN: usize = 20;

    pub fn write(&self) -> [u8; Self::LEN] {
        let mut d = [0u8; Self::LEN];
        d[0] = KIND_NACK;
        // d[1] is reserved flags (0).
        d[2..4].copy_from_slice(&self.epoch.to_le_bytes());
        d[4..8].copy_from_slice(&self.frame.to_le_bytes());
        d[8..10].copy_from_slice(&self.base_index.to_le_bytes());
        d[10..12].copy_from_slice(&self.frag_count.to_le_bytes());
        d[12..20].copy_from_slice(&self.missing_mask.to_le_bytes());
        d
    }

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::LEN || bytes[0] != KIND_NACK {
            return None;
        }
        let epoch = u16::from_le_bytes([bytes[2], bytes[3]]);
        let frame = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let base_index = u16::from_le_bytes([bytes[8], bytes[9]]);
        let frag_count = u16::from_le_bytes([bytes[10], bytes[11]]);
        let missing_mask = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
        if frag_count == 0 || base_index >= frag_count || missing_mask == 0 {
            return None;
        }
        let max_bit = 63 - missing_mask.leading_zeros();
        if base_index as u32 + max_bit >= frag_count as u32 {
            return None;
        }
        Some(Self { epoch, frame, base_index, frag_count, missing_mask })
    }

    /// Zero-allocation ascending iterator over all fragment indices set in `missing_mask`.
    pub fn missing_indices(&self) -> impl Iterator<Item = u16> + use<> {
        let base = self.base_index;
        let valid_len = self.frag_count.saturating_sub(base) as u32;
        let mut mask = if valid_len == 0 {
            0
        } else if valid_len >= 64 {
            self.missing_mask
        } else {
            self.missing_mask & ((1u64 << valid_len) - 1)
        };
        std::iter::from_fn(move || {
            if mask == 0 {
                return None;
            }
            let bit = mask.trailing_zeros() as u16;
            mask &= mask - 1;
            Some(base + bit)
        })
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
/// u8   flags      bit 0 (`FLAG_START`): the first packet after a pause (the sender stops while
///                 there is nothing but silence): start the playout buffer afresh
///                 bit 1 (`FLAG_RED`): payload carries RED-framed primary + previous Opus packet
/// u16  0
/// u32  seq        counts up by one per packet
/// u64  time_us    when it was captured, on the sender's session clock
/// ...  payload    one encoded packet (Opus), or RED payload when `FLAG_RED` is set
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
        self.write_with_flags(0)
    }

    /// As [`Self::write`], OR-ing `extra_flags` (such as [`FLAG_RED`]) into the header flags byte.
    pub fn write_with_flags(&self, extra_flags: u8) -> Vec<u8> {
        let mut d = Vec::with_capacity(Self::HEADER + self.data.len());
        d.push(self.kind);
        d.push((if self.start { FLAG_START } else { 0 }) | extra_flags);
        d.extend_from_slice(&[0, 0]);
        d.extend_from_slice(&self.seq.to_le_bytes());
        d.extend_from_slice(&self.time_us.to_le_bytes());
        d.extend_from_slice(&self.data);
        d
    }

    pub fn parse(d: &[u8]) -> Result<Self, Error> {
        Ok(Self::parse_with_flags(d)?.0)
    }

    /// As [`Self::parse`], also returning the raw header flags byte (e.g. to check [`FLAG_RED`]).
    pub fn parse_with_flags(d: &[u8]) -> Result<(Self, u8), Error> {
        if d.len() < Self::HEADER {
            return Err(Error::Truncated("sound datagram"));
        }
        let flags = d[1];
        Ok((
            Self {
                kind: d[0],
                start: flags & FLAG_START != 0,
                seq: u32::from_le_bytes(d[4..8].try_into().unwrap()),
                time_us: u64::from_le_bytes(d[8..16].try_into().unwrap()),
                data: d[Self::HEADER..].to_vec(),
            },
            flags,
        ))
    }

    /// Pack a redundant previous Opus packet and the current primary packet into one [`FLAG_RED`]
    /// payload in RFC-2198 order: `[prev_len: u16 LE][prev][curr]`.
    pub fn pack_red(prev: &[u8], curr: &[u8]) -> Option<Vec<u8>> {
        let prev_len = u16::try_from(prev.len()).ok()?;
        let mut out = Vec::with_capacity(2 + prev.len() + curr.len());
        out.extend_from_slice(&prev_len.to_le_bytes());
        out.extend_from_slice(prev);
        out.extend_from_slice(curr);
        Some(out)
    }

    /// Split a [`FLAG_RED`] payload (`[prev_len: u16 LE][prev][curr]`) into `(prev, curr)`.
    pub fn unpack_red(payload: &[u8]) -> Option<(&[u8], &[u8])> {
        if payload.len() < 2 {
            return None;
        }
        let prev_len = u16::from_le_bytes([payload[0], payload[1]]) as usize;
        let split = 2usize.checked_add(prev_len)?;
        if split > payload.len() {
            return None;
        }
        Some((&payload[2..split], &payload[split..]))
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

    #[test]
    fn wan_datagrams_roundtrip_and_malformed_slices() {
        let lost = LostDatagram { epoch: 0x1234, first: 100, last: 105, seq: 77 };
        let lbytes = lost.write();
        assert_eq!(lbytes.len(), LostDatagram::LEN);
        assert_eq!(lbytes[0], KIND_LOST);
        assert_eq!(LostDatagram::parse(&lbytes), Some(lost));
        for n in 0..LostDatagram::LEN {
            assert_eq!(LostDatagram::parse(&lbytes[..n]), None);
        }
        let mut wrong_kind = lbytes;
        wrong_kind[0] = KIND_VSYNC;
        assert_eq!(LostDatagram::parse(&wrong_kind), None);
        // Inverted range (first > last) is rejected.
        let inverted = LostDatagram { epoch: 1, first: 20, last: 19, seq: 1 }.write();
        assert_eq!(LostDatagram::parse(&inverted), None);

        let vsync = VsyncDatagram { next_vsync_host_us: 0x0102_0304_0506_0708, period_us: 8333, margin_us: 1500 };
        let vbytes = vsync.write();
        assert_eq!(vbytes.len(), VsyncDatagram::LEN);
        assert_eq!(vbytes[0], KIND_VSYNC);
        assert_eq!(VsyncDatagram::parse(&vbytes), Some(vsync));
        for n in 0..VsyncDatagram::LEN {
            assert_eq!(VsyncDatagram::parse(&vbytes[..n]), None);
        }
        let mut bad_vsync = vbytes;
        bad_vsync[0] = KIND_FEEDBACK;
        assert_eq!(VsyncDatagram::parse(&bad_vsync), None);

        let fb = FeedbackDatagram { repaired_delta: 12, lost_delta: 1, reorder_saved_delta: 4, owd_jitter_us: 1850 };
        let fbytes = fb.write();
        assert_eq!(fbytes.len(), FeedbackDatagram::LEN);
        assert_eq!(fbytes[0], KIND_FEEDBACK);
        assert_eq!(FeedbackDatagram::parse(&fbytes), Some(fb));
        for n in 0..FeedbackDatagram::LEN {
            assert_eq!(FeedbackDatagram::parse(&fbytes[..n]), None);
        }
        let mut bad_fb = fbytes;
        bad_fb[0] = KIND_LOST;
        assert_eq!(FeedbackDatagram::parse(&bad_fb), None);

        // Deterministic malformed/fuzz slices of lengths 0..=32 never panic.
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for len in 0..=32 {
            for kind in [0u8, KIND_LOST, KIND_VSYNC, KIND_FEEDBACK, 255] {
                let mut buf = vec![0u8; len];
                for b in &mut buf {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    *b = (seed >> 56) as u8;
                }
                if let Some(first) = buf.first_mut() {
                    *first = kind;
                }
                if let Some(parsed) = LostDatagram::parse(&buf) {
                    assert!(parsed.first <= parsed.last);
                }
                let _ = VsyncDatagram::parse(&buf);
                let _ = FeedbackDatagram::parse(&buf);
            }
        }
    }

    #[test]
    fn sound_red_flag_and_payload_framing() {
        assert_eq!(FLAG_START, 0x01);
        assert_eq!(FLAG_RED, 0x02);

        let prev = [1u8, 2, 3];
        let curr = [10u8, 20, 30, 40];
        let red_payload = Packet::pack_red(&prev, &curr).unwrap();
        assert_eq!(Packet::unpack_red(&red_payload), Some((&prev[..], &curr[..])));
        assert_eq!(Packet::unpack_red(&[]), None);
        assert_eq!(Packet::unpack_red(&[0]), None);
        assert_eq!(Packet::unpack_red(&[5, 0, 1, 2]), None); // prev_len exceeds buffer

        let pkt = Packet { kind: KIND_SOUND, start: true, seq: 99, time_us: 555_000, data: red_payload };
        let wire = pkt.write_with_flags(FLAG_RED);
        assert_eq!(wire[1], FLAG_START | FLAG_RED);
        let (parsed, flags) = Packet::parse_with_flags(&wire).unwrap();
        assert_eq!(parsed, pkt);
        assert_eq!(flags, FLAG_START | FLAG_RED);
        assert_eq!(Packet::parse(&wire).unwrap(), pkt);
    }

    #[test]
    fn gamepad_button_edge_flag_helpers() {
        let ev = crate::input::Event::Gamepad {
            pad: 1,
            flags: GAMEPAD_FLAG_CONNECTED,
            buttons: 0x3005,
            left_trigger: 0.5,
            right_trigger: 1.0,
            left_x: -0.25,
            left_y: 0.75,
            right_x: 0.0,
            right_y: -1.0,
        };
        let dg_edge = InputDatagram::from_gamepad_event(&ev, 42, true).unwrap();
        let bytes = dg_edge.write();
        let parsed = InputDatagram::parse(&bytes).unwrap();
        assert_eq!(parsed, dg_edge);
        if let InputDatagram::Gamepad { flags, seq, .. } = parsed {
            assert_eq!(flags, GAMEPAD_FLAG_CONNECTED | FLAG_BUTTON_EDGE);
            assert_eq!(seq, 42);
        } else {
            panic!("expected Gamepad datagram");
        }
        assert_eq!(parsed.to_gamepad_event(), Some(ev));
        assert!(InputDatagram::from_gamepad_event(&crate::input::Event::Display(0), 1, false).is_none());
    }

    #[test]
    fn nack_datagram_roundtrip_iterator_and_validation() {
        // Basic roundtrip and exact wire layout.
        let nack = NackDatagram {
            epoch: 0x0102,
            frame: 0x0304_0506,
            base_index: 0,
            frag_count: 40,
            missing_mask: (1 << 0) | (1 << 3) | (1 << 10) | (1 << 39),
        };
        let bytes = nack.write();
        assert_eq!(bytes.len(), NackDatagram::LEN);
        assert_eq!(bytes[0], KIND_NACK);
        assert_eq!(bytes[1], 0);
        assert_eq!(&bytes[2..4], &0x0102u16.to_le_bytes());
        assert_eq!(&bytes[4..8], &0x0304_0506u32.to_le_bytes());
        assert_eq!(&bytes[8..10], &0u16.to_le_bytes());
        assert_eq!(&bytes[10..12], &40u16.to_le_bytes());
        assert_eq!(&bytes[12..20], &nack.missing_mask.to_le_bytes());
        assert_eq!(NackDatagram::parse(&bytes), Some(nack));
        assert_eq!(nack.missing_indices().collect::<Vec<_>>(), vec![0, 3, 10, 39]);

        // Large frame (>64 fragments) with base_index > 0.
        let large = NackDatagram {
            epoch: 7,
            frame: 999,
            base_index: 90,
            frag_count: 140,
            missing_mask: (1 << 0) | (1 << 5) | (1 << 49),
        };
        let lbytes = large.write();
        assert_eq!(NackDatagram::parse(&lbytes), Some(large));
        assert_eq!(large.missing_indices().collect::<Vec<_>>(), vec![90, 95, 139]);

        // Full 64-bit window on a large frame and temporary-value iterator ergonomics.
        let full64 = NackDatagram {
            epoch: 2,
            frame: 12,
            base_index: 64,
            frag_count: 128,
            missing_mask: u64::MAX,
        };
        assert_eq!(NackDatagram::parse(&full64.write()), Some(full64));
        let indices: Vec<u16> = NackDatagram { ..full64 }.missing_indices().collect();
        assert_eq!(indices, (64..128).collect::<Vec<u16>>());

        // Upper boundary of u16 fragment space without overflow.
        let edge = NackDatagram {
            epoch: 1,
            frame: 1,
            base_index: u16::MAX - 1,
            frag_count: u16::MAX,
            missing_mask: 1,
        };
        assert_eq!(NackDatagram::parse(&edge.write()), Some(edge));
        assert_eq!(edge.missing_indices().collect::<Vec<_>>(), vec![u16::MAX - 1]);

        // Truncated slices and wrong kind byte are rejected.
        for n in 0..NackDatagram::LEN {
            assert_eq!(NackDatagram::parse(&bytes[..n]), None);
        }
        let mut wrong_kind = bytes;
        wrong_kind[0] = KIND_LOST;
        assert_eq!(NackDatagram::parse(&wrong_kind), None);

        // Rejection of invalid masks and bounds.
        for bad in [
            // missing_mask == 0
            NackDatagram { epoch: 1, frame: 1, base_index: 0, frag_count: 10, missing_mask: 0 },
            // frag_count == 0
            NackDatagram { epoch: 1, frame: 1, base_index: 0, frag_count: 0, missing_mask: 1 },
            // base_index == frag_count
            NackDatagram { epoch: 1, frame: 1, base_index: 10, frag_count: 10, missing_mask: 1 },
            // base_index > frag_count
            NackDatagram { epoch: 1, frame: 1, base_index: 12, frag_count: 10, missing_mask: 1 },
            // bit set at exact frag_count boundary (38 + 2 == 40)
            NackDatagram { epoch: 1, frame: 1, base_index: 38, frag_count: 40, missing_mask: 0b100 },
            // bit 63 set when frag_count == 63
            NackDatagram { epoch: 1, frame: 1, base_index: 0, frag_count: 63, missing_mask: 1u64 << 63 },
            // u16 overflow past u16::MAX
            NackDatagram { epoch: 1, frame: 1, base_index: u16::MAX - 1, frag_count: u16::MAX, missing_mask: 0b10 },
        ] {
            assert_eq!(NackDatagram::parse(&bad.write()), None, "expected None for {bad:?}");
        }

        // Manually constructed out-of-range NackDatagram still clamps safely in missing_indices().
        let manual_oob = NackDatagram {
            epoch: 0,
            frame: 0,
            base_index: u16::MAX - 2,
            frag_count: u16::MAX,
            missing_mask: u64::MAX,
        };
        assert_eq!(manual_oob.missing_indices().collect::<Vec<_>>(), vec![u16::MAX - 2, u16::MAX - 1]);

        // Deterministic malformed/fuzz slices of lengths 0..=32 never panic and satisfy all invariants.
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        for len in 0..=32 {
            for kind in [0u8, KIND_NACK, KIND_LOST, 255] {
                let mut buf = vec![0u8; len];
                for b in &mut buf {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    *b = (seed >> 56) as u8;
                }
                if let Some(first) = buf.first_mut() {
                    *first = kind;
                }
                if let Some(parsed) = NackDatagram::parse(&buf) {
                    assert!(parsed.frag_count > 0);
                    assert!(parsed.base_index < parsed.frag_count);
                    assert_ne!(parsed.missing_mask, 0);
                    let idxs: Vec<u16> = parsed.missing_indices().collect();
                    assert_eq!(idxs.len(), parsed.missing_mask.count_ones() as usize);
                    assert!(idxs.iter().all(|&i| i >= parsed.base_index && i < parsed.frag_count));
                }
            }
        }
    }

    #[test]
    fn all_datagram_kinds_are_globally_unique() {
        let kinds = [
            crate::video::KIND_VIDEO,
            crate::video::KIND_CURSOR,
            KIND_SOUND,
            KIND_MIC,
            KIND_CAMERA,
            crate::video::KIND_VIDEO2,
            crate::video::KIND_PARITY,
            KIND_INPUT,
            KIND_RUMBLE,
            crate::video::KIND_FRAME_TIMING,
            crate::video::KIND_PARITY_INTERLEAVED,
            KIND_LOST,
            KIND_VSYNC,
            KIND_FEEDBACK,
            KIND_NACK,
        ];
        let set: std::collections::HashSet<u8> = kinds.into_iter().collect();
        assert_eq!(set.len(), kinds.len());
    }
}
