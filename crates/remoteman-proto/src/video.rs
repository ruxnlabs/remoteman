//! Video on the wire: each frame is cut into fragments, one per datagram, and put together again
//! on the other side.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use crate::Error;

pub const KIND_VIDEO: u8 = 1;
pub const KIND_CURSOR: u8 = 2;
/// A second display's picture: laid out as `KIND_VIDEO`, with epochs and frame numbers of its own.
pub const KIND_VIDEO2: u8 = 6;
/// Parity for a group of the first picture's fragments (docs/PROTOCOL.md, "Parity"), sent only to
/// a client that asked for it with `"parity":true` in its hello.
pub const KIND_PARITY: u8 = 7;
/// The fragments one parity datagram covers, as the core's host sends them.
pub const PARITY_GROUP: usize = 10;
/// Optional host timestamps for a primary frame, requested with `"frame_timing":true`.
pub const KIND_FRAME_TIMING: u8 = 10;
/// Interleaved XOR parity for burst-loss resilience (negotiated via `fec_interleaved_v1`).
pub const KIND_PARITY_INTERLEAVED: u8 = 11;
/// Maximum number of interleaved XOR lanes supported in one `KIND_PARITY_INTERLEAVED` block.
pub const MAX_INTERLEAVED_STRIDE: u8 = 8;

/// One measurement on the host's session clock. Match all of epoch, number and capture_us
/// to the picture. Losing this datagram never holds up a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameTiming {
    pub epoch: u16,
    pub number: u32,
    pub capture_us: u64,
    pub encode_start_us: u64,
    pub encode_end_us: u64,
    /// Just before handing the frame to QUIC, after queueing and fragmentation.
    pub send_us: u64,
}

impl FrameTiming {
    pub const LEN: usize = 40;

    pub fn write(&self) -> Vec<u8> {
        let mut d = Vec::with_capacity(Self::LEN);
        d.push(KIND_FRAME_TIMING);
        d.push(0); // reserved
        d.extend_from_slice(&self.epoch.to_le_bytes());
        d.extend_from_slice(&self.number.to_le_bytes());
        for us in [self.capture_us, self.encode_start_us, self.encode_end_us, self.send_us] {
            d.extend_from_slice(&us.to_le_bytes());
        }
        d
    }

    pub fn parse(d: &[u8]) -> Result<Self, Error> {
        if d.len() < Self::LEN {
            return Err(Error::Truncated("frame timing"));
        }
        if d.len() > Self::LEN {
            return Err(Error::TooLong(d.len()));
        }
        if d[0] != KIND_FRAME_TIMING {
            return Err(Error::Unknown("datagram kind", d[0] as u32));
        }
        if d[1] != 0 {
            return Err(Error::Unknown("frame timing flags", d[1] as u32));
        }
        let us = |i: usize| u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
        let t = Self {
            epoch: u16::from_le_bytes([d[2], d[3]]),
            number: u32::from_le_bytes(d[4..8].try_into().unwrap()),
            capture_us: us(8),
            encode_start_us: us(16),
            encode_end_us: us(24),
            send_us: us(32),
        };
        if t.capture_us > t.encode_start_us || t.encode_start_us > t.encode_end_us || t.encode_end_us > t.send_us {
            return Err(Error::InvalidTiming);
        }
        Ok(t)
    }
}

/// The host's cursor position, sent to clients that draw the cursor themselves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorAt {
    pub epoch: u16,
    /// False: the cursor isn't on this display.
    pub visible: bool,
    /// Fractions (0 to 1) of the display from its top left.
    pub x: f32,
    pub y: f32,
}

impl CursorAt {
    pub const LEN: usize = 12;
    const SEQUENCE: u8 = 2;
    const MOTION: u8 = 4;

    /// Old readers consume the same twelve-byte prefix and ignore the extension.
    pub fn write_numbered(&self, sequence: u32) -> Vec<u8> {
        self.write_feedback(sequence, None)
    }

    /// The optional last relative motion processed by the host follows the cursor sequence.
    pub fn write_feedback(&self, sequence: u32, motion: Option<u64>) -> Vec<u8> {
        let mut d = self.write();
        d[1] |= Self::SEQUENCE;
        d.extend_from_slice(&sequence.to_le_bytes());
        if let Some(number) = motion {
            d[1] |= Self::MOTION;
            d.extend_from_slice(&number.to_le_bytes());
        }
        d
    }

    pub fn parse_numbered(d: &[u8]) -> Result<(Self, Option<u32>), Error> {
        let (at, sequence, _) = Self::parse_feedback(d)?;
        Ok((at, sequence))
    }

    pub fn parse_feedback(d: &[u8]) -> Result<(Self, Option<u32>, Option<u64>), Error> {
        let at = Self::parse(d)?;
        let expected = match d[1] & (Self::SEQUENCE | Self::MOTION) {
            0 => Self::LEN,
            Self::SEQUENCE => Self::LEN + 4,
            flags if flags == (Self::SEQUENCE | Self::MOTION) => Self::LEN + 4 + 8,
            _ => return Err(Error::Unknown("cursor flags", d[1] as u32)),
        };
        if d.len() < expected {
            return Err(Error::Truncated("cursor feedback"));
        }
        let sequence = (d[1] & Self::SEQUENCE != 0)
            .then(|| u32::from_le_bytes(d[Self::LEN..Self::LEN + 4].try_into().unwrap()));
        let motion = (d[1] & Self::MOTION != 0)
            .then(|| u64::from_le_bytes(d[Self::LEN + 4..expected].try_into().unwrap()));
        Ok((at, sequence, motion))
    }

    pub fn write(&self) -> Vec<u8> {
        let mut d = Vec::with_capacity(Self::LEN);
        d.push(KIND_CURSOR);
        d.push(self.visible as u8);
        d.extend_from_slice(&self.epoch.to_le_bytes());
        d.extend_from_slice(&self.x.to_le_bytes());
        d.extend_from_slice(&self.y.to_le_bytes());
        d
    }

    pub fn parse(d: &[u8]) -> Result<Self, Error> {
        if d.len() < Self::LEN || d[0] != KIND_CURSOR {
            return Err(Error::Truncated("cursor datagram"));
        }
        Ok(Self {
            visible: d[1] & 1 != 0,
            epoch: u16::from_le_bytes([d[2], d[3]]),
            x: f32::from_le_bytes(d[4..8].try_into().unwrap()),
            y: f32::from_le_bytes(d[8..12].try_into().unwrap()),
        })
    }
}
pub const HEADER: usize = 20;
const FLAG_KEY: u8 = 1;
const FLAG_RECOVERY: u8 = 2;

/// The header of one video datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fragment {
    pub key: bool,
    /// The first frame after a reported loss that leans on nothing the client missed.
    pub recovery: bool,
    pub epoch: u16,
    pub frame: u32,
    pub index: u16,
    pub count: u16,
    pub capture_us: u64,
}

impl Fragment {
    pub fn write(&self, out: &mut Vec<u8>) {
        self.write_as(KIND_VIDEO, out);
    }

    /// As [`Self::write`], for another stream in the same layout (the device's camera).
    pub fn write_as(&self, kind: u8, out: &mut Vec<u8>) {
        out.push(kind);
        out.push(if self.key { FLAG_KEY } else { 0 } | if self.recovery { FLAG_RECOVERY } else { 0 });
        out.extend_from_slice(&self.epoch.to_le_bytes());
        out.extend_from_slice(&self.frame.to_le_bytes());
        out.extend_from_slice(&self.index.to_le_bytes());
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.capture_us.to_le_bytes());
    }

    /// Split a datagram into its header and payload.
    pub fn parse(d: &[u8]) -> Result<(Self, &[u8]), Error> {
        Self::parse_as(KIND_VIDEO, d)
    }

    /// As [`Self::parse`], for another stream in the same layout.
    pub fn parse_as(kind: u8, d: &[u8]) -> Result<(Self, &[u8]), Error> {
        if d.len() < HEADER {
            return Err(Error::Truncated("video datagram"));
        }
        if d[0] != kind {
            return Err(Error::Unknown("datagram kind", d[0] as u32));
        }
        let u16_at = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        let f = Self {
            key: d[1] & FLAG_KEY != 0,
            recovery: d[1] & FLAG_RECOVERY != 0,
            epoch: u16_at(2),
            frame: u32::from_le_bytes(d[4..8].try_into().unwrap()),
            index: u16_at(8),
            count: u16_at(10),
            capture_us: u64::from_le_bytes(d[12..20].try_into().unwrap()),
        };
        if f.count == 0 || f.index >= f.count {
            return Err(Error::Truncated("fragment numbering"));
        }
        Ok((f, &d[HEADER..]))
    }
}

/// Cut `frame` into datagrams of at most `max` bytes each (header included).
pub fn fragment(frame: &[u8], key: bool, recovery: bool, epoch: u16, number: u32, capture_us: u64, max: usize) -> Vec<Vec<u8>> {
    fragment_as(KIND_VIDEO, frame, key, recovery, epoch, number, capture_us, max)
}

/// As [`fragment`], for another stream in the same layout (the device's camera).
#[allow(clippy::too_many_arguments)]
pub fn fragment_as(kind: u8, frame: &[u8], key: bool, recovery: bool, epoch: u16, number: u32, capture_us: u64, max: usize) -> Vec<Vec<u8>> {
    let room = max.saturating_sub(HEADER).max(1);
    let count = frame.len().div_ceil(room).max(1);
    assert!(count <= u16::MAX as usize, "frame too large for the fragment counter");
    (0..count)
        .map(|i| {
            let part = &frame[(i * room).min(frame.len())..((i + 1) * room).min(frame.len())];
            let mut d = Vec::with_capacity(HEADER + part.len());
            Fragment { key, recovery, epoch, frame: number, index: i as u16, count: count as u16, capture_us }.write_as(kind, &mut d);
            d.extend_from_slice(part);
            d
        })
        .collect()
}

/// The header of one parity datagram: the XOR of the payloads of `n` fragments of a frame, the
/// ones from `first` on (shorter ones padded with zeros to the longest, which is the parity's own
/// length). One missing fragment of such a group is the XOR of the parity and the others; its
/// length is the parity's, unless it is the frame's last, whose length is `last_len`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parity {
    pub key: bool,
    pub recovery: bool,
    pub epoch: u16,
    pub frame: u32,
    pub first: u16,
    /// The frame's fragment count.
    pub count: u16,
    pub n: u8,
    /// The payload length of the frame's last fragment.
    pub last_len: u16,
    pub capture_us: u64,
}

pub const PARITY_HEADER: usize = 24;

impl Parity {
    pub fn write(&self, out: &mut Vec<u8>) {
        out.push(KIND_PARITY);
        out.push(if self.key { FLAG_KEY } else { 0 } | if self.recovery { FLAG_RECOVERY } else { 0 });
        out.extend_from_slice(&self.epoch.to_le_bytes());
        out.extend_from_slice(&self.frame.to_le_bytes());
        out.extend_from_slice(&self.first.to_le_bytes());
        out.extend_from_slice(&self.count.to_le_bytes());
        out.push(self.n);
        out.push(0);
        out.extend_from_slice(&self.last_len.to_le_bytes());
        out.extend_from_slice(&self.capture_us.to_le_bytes());
    }

    pub fn parse(d: &[u8]) -> Result<(Self, &[u8]), Error> {
        if d.len() < PARITY_HEADER {
            return Err(Error::Truncated("parity datagram"));
        }
        if d[0] != KIND_PARITY {
            return Err(Error::Unknown("datagram kind", d[0] as u32));
        }
        let u16_at = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        let p = Self {
            key: d[1] & FLAG_KEY != 0,
            recovery: d[1] & FLAG_RECOVERY != 0,
            epoch: u16_at(2),
            frame: u32::from_le_bytes(d[4..8].try_into().unwrap()),
            first: u16_at(8),
            count: u16_at(10),
            n: d[12],
            last_len: u16_at(14),
            capture_us: u64::from_le_bytes(d[16..24].try_into().unwrap()),
        };
        let len = d.len() - PARITY_HEADER;
        if p.count == 0 || p.n == 0 || p.first as usize + p.n as usize > p.count as usize || p.last_len as usize > len {
            return Err(Error::Truncated("parity numbering"));
        }
        Ok((p, &d[PARITY_HEADER..]))
    }
}

/// The size the data datagrams of a frame are cut to when parity goes with them, so that the
/// parity datagram (a longer header) fits the same limit `max`. A copy of the frame sent again
/// with [`fragment_as`] must be cut to this size too.
pub fn parity_cut(max: usize) -> usize {
    max.saturating_sub(PARITY_HEADER - HEADER).max(HEADER + 1)
}

/// As [`fragment`], with a parity datagram after each group of `group` data fragments (and after
/// the last, partial group). The datagrams are the same size at most: the data fragments give up
/// the difference between the two headers.
#[allow(clippy::too_many_arguments)]
pub fn fragment_with_parity(frame: &[u8], key: bool, recovery: bool, epoch: u16, number: u32, capture_us: u64, max: usize, group: usize) -> Vec<Vec<u8>> {
    let group = group.clamp(1, 255);
    let data = fragment(frame, key, recovery, epoch, number, capture_us, parity_cut(max));
    let count = data.len();
    let last_len = data[count - 1].len() - HEADER;
    let mut out = Vec::with_capacity(count + count.div_ceil(group));
    for (g, chunk) in data.chunks(group).enumerate() {
        let len = chunk.iter().map(|d| d.len() - HEADER).max().unwrap_or(0);
        let mut x = vec![0u8; len];
        for d in chunk {
            for (a, b) in x.iter_mut().zip(&d[HEADER..]) {
                *a ^= b;
            }
        }
        let mut p = Vec::with_capacity(PARITY_HEADER + len);
        Parity { key, recovery, epoch, frame: number, first: (g * group) as u16, count: count as u16, n: chunk.len() as u8, last_len: last_len as u16, capture_us }.write(&mut p);
        p.extend_from_slice(&x);
        out.extend(chunk.iter().cloned());
        out.push(p);
    }
    out
}

/// Wire header size in bytes for [`KIND_PARITY_INTERLEAVED`], matching [`PARITY_HEADER`] so
/// data fragments cut with [`parity_cut`] leave exact room for interleaved parity within `max`.
pub const INTERLEAVED_PARITY_HEADER: usize = 24;

/// Header of one interleaved XOR parity datagram (`KIND_PARITY_INTERLEAVED`).
///
/// Covers `group_len` fragments starting at `group_start` stepped by `stride`:
/// indices `group_start, group_start + stride, ..., group_start + (group_len - 1) * stride`.
/// `xor_len` is the XOR of the `u16` payload lengths of every covered fragment, allowing any
/// single missing fragment (including a shorter tail fragment) to be rebuilt bit-exact.
///
/// Wire layout (24 bytes, little-endian):
/// - `[0]`     `KIND_PARITY_INTERLEAVED` (11)
/// - `[1]`     flags (`FLAG_KEY = 1`, `FLAG_RECOVERY = 2`)
/// - `[2..4]`  `epoch: u16`
/// - `[4..8]`  `frame: u32`
/// - `[8..10]` `group_start: u16`
/// - `[10..12]` `frag_count: u16`
/// - `[12]`    `group_len: u8` (`1..=255`)
/// - `[13]`    `(stride & 0x0F) | ((lane & 0x0F) << 4)` (`stride` in `1..=8`, `lane < stride`)
/// - `[14..16]` `xor_len: u16`
/// - `[16..24]` `capture_us: u64`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterleavedParity {
    pub key: bool,
    pub recovery: bool,
    pub stride: u8,
    pub epoch: u16,
    pub frame: u32,
    pub lane: u8,
    pub group_start: u16,
    pub group_len: u8,
    pub frag_count: u16,
    pub xor_len: u16,
    pub capture_us: u64,
}

impl InterleavedParity {
    pub fn write(&self, out: &mut Vec<u8>) {
        debug_assert!((1..=MAX_INTERLEAVED_STRIDE).contains(&self.stride));
        debug_assert!(self.lane < self.stride);
        debug_assert!(self.group_len > 0);
        out.push(KIND_PARITY_INTERLEAVED);
        out.push(if self.key { FLAG_KEY } else { 0 } | if self.recovery { FLAG_RECOVERY } else { 0 });
        out.extend_from_slice(&self.epoch.to_le_bytes());
        out.extend_from_slice(&self.frame.to_le_bytes());
        out.extend_from_slice(&self.group_start.to_le_bytes());
        out.extend_from_slice(&self.frag_count.to_le_bytes());
        out.push(self.group_len);
        out.push((self.stride & 0x0F) | ((self.lane & 0x0F) << 4));
        out.extend_from_slice(&self.xor_len.to_le_bytes());
        out.extend_from_slice(&self.capture_us.to_le_bytes());
    }

    pub fn parse(d: &[u8]) -> Result<(Self, &[u8]), Error> {
        if d.len() < INTERLEAVED_PARITY_HEADER {
            return Err(Error::Truncated("interleaved parity datagram"));
        }
        if d[0] != KIND_PARITY_INTERLEAVED {
            return Err(Error::Unknown("datagram kind", d[0] as u32));
        }
        let u16_at = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        let stride = d[13] & 0x0F;
        let lane = d[13] >> 4;
        let p = Self {
            key: d[1] & FLAG_KEY != 0,
            recovery: d[1] & FLAG_RECOVERY != 0,
            stride,
            epoch: u16_at(2),
            frame: u32::from_le_bytes(d[4..8].try_into().unwrap()),
            lane,
            group_start: u16_at(8),
            group_len: d[12],
            frag_count: u16_at(10),
            xor_len: u16_at(14),
            capture_us: u64::from_le_bytes(d[16..24].try_into().unwrap()),
        };
        if p.stride == 0 || p.stride > MAX_INTERLEAVED_STRIDE || p.lane >= p.stride || p.frag_count == 0 || p.group_len == 0 {
            return Err(Error::Truncated("interleaved parity numbering"));
        }
        let last_idx = (p.group_start as usize)
            .checked_add((p.group_len as usize - 1) * p.stride as usize);
        if last_idx.is_none_or(|idx| idx >= p.frag_count as usize) {
            return Err(Error::Truncated("interleaved parity numbering"));
        }
        Ok((p, &d[INTERLEAVED_PARITY_HEADER..]))
    }
}

/// Cut `frame` into `KIND_VIDEO` data datagrams (sized via [`parity_cut`]) followed after each
/// block of up to `stride * group_size` fragments by `eff_stride` [`KIND_PARITY_INTERLEAVED`]
/// datagrams.
///
/// With `stride = 4, group_size = 10` (40 data + 4 parity packets), losing any 4 consecutive
/// packets anywhere in the block — including across the data/parity boundary — repairs 100% of
/// them with zero RTT penalty at ~10% overhead. Small frames and trailing partial blocks clamp
/// their effective stride to `min(stride, block_len)` so no empty lanes are emitted.
pub fn fragment_with_interleaved_parity(max: usize, frame: &Frame, stride: u8, group_size: usize) -> Vec<Vec<u8>> {
    let req_stride = stride.clamp(1, MAX_INTERLEAVED_STRIDE) as usize;
    let group_size = group_size.clamp(1, 255);
    let cut = parity_cut(max).min(HEADER + u16::MAX as usize);
    let data = fragment(&frame.data, frame.key, frame.recovery, frame.epoch, frame.number, frame.capture_us, cut);
    let count = data.len();
    let block_cap = req_stride * group_size;
    let block_count = count.div_ceil(block_cap);
    let mut out = Vec::with_capacity(count + block_count * req_stride);

    let mut block_start = 0usize;
    while block_start < count {
        let block_end = (block_start + block_cap).min(count);
        let block_len = block_end - block_start;
        let eff_stride = req_stride.min(block_len);

        out.extend(data[block_start..block_end].iter().cloned());

        // Emit lanes in cyclic order starting at `block_len % eff_stride` so even a partial
        // block has `eff_stride` distinct lanes in every consecutive window straddling data/parity.
        let first_lane = block_len % eff_stride;
        for step in 0..eff_stride {
            let lane = (first_lane + step) % eff_stride;
            let group_start = block_start + lane;
            let group_len = (block_len - 1 - lane) / eff_stride + 1;

            let mut max_len = 0usize;
            let mut xor_len = 0u16;
            for j in 0..group_len {
                let payload_len = data[group_start + j * eff_stride].len() - HEADER;
                max_len = max_len.max(payload_len);
                xor_len ^= payload_len as u16;
            }
            let mut x = vec![0u8; max_len];
            for j in 0..group_len {
                let payload = &data[group_start + j * eff_stride][HEADER..];
                for (a, b) in x.iter_mut().zip(payload) {
                    *a ^= b;
                }
            }
            let mut p = Vec::with_capacity(INTERLEAVED_PARITY_HEADER + max_len);
            InterleavedParity {
                key: frame.key,
                recovery: frame.recovery,
                stride: eff_stride as u8,
                epoch: frame.epoch,
                frame: frame.number,
                lane: lane as u8,
                group_start: group_start as u16,
                group_len: group_len as u8,
                frag_count: count as u16,
                xor_len,
                capture_us: frame.capture_us,
            }
            .write(&mut p);
            p.extend_from_slice(&x);
            out.push(p);
        }

        block_start = block_end;
    }
    out
}

/// A whole frame, put back together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub key: bool,
    /// See [`Fragment::recovery`].
    pub recovery: bool,
    pub epoch: u16,
    pub number: u32,
    pub capture_us: u64,
    pub data: Vec<u8>,
}

/// Diagnostics from [`Reassembler`] for WAN telemetry and adaptive FEC/pacing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReassemblerStats {
    /// Fragments rebuilt from parity (`KIND_PARITY` or `KIND_PARITY_INTERLEAVED`).
    pub repaired: u64,
    /// Older frames rescued by the reorder grace window instead of being evicted prematurely.
    pub reorder_saved: u64,
    /// Older missing/incomplete frames evicted when the reorder grace window expired or queue filled.
    pub reorder_evicted: u64,
    /// New data fragments that arrived with a lower index than a fragment already seen in that frame.
    pub ooo_packets: u64,
    /// Elapsed time (in microseconds) from first packet to completion of the last delivered frame.
    pub last_fragment_spread_us: u64,
    /// Selective fragment NACK datagrams emitted by [`Reassembler::collect_nacks`].
    pub nack_sent: u64,
    /// Previously NACKed fragments that later arrived and filled a missing slot.
    pub nack_repaired: u64,
}

/// Result of feeding one datagram to [`Reassembler::push_at`] or draining expired frames.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushOutcome {
    /// Completed frames ready for decode, in ascending frame-number order.
    pub frames: Vec<Frame>,
    /// Range `(first, last)` of frames newly given up during this call, if any.
    pub missed: Option<(u32, u32)>,
}

/// Safety bounds on the video/camera reassembler so malformed or malicious datagrams cannot
/// exhaust memory.
const MAX_PARTIAL_FRAMES: usize = 16;
const MAX_READY_FRAMES: usize = 4;
const MAX_FRAGMENTS_PER_FRAME: usize = 4096;
const MAX_BUFFERED_BYTES: usize = 16 << 20;

#[derive(Clone, Copy)]
enum ParityLen {
    /// Legacy `KIND_PARITY`: every fragment has `data.len()` except `count - 1` (`last_len`).
    LegacyLastLen(usize),
    /// Interleaved `KIND_PARITY_INTERLEAVED`: XOR of all covered fragments' payload lengths.
    XorLen(u16),
}

struct Group {
    first: usize,
    stride: usize,
    n: usize,
    len_mode: ParityLen,
    data: Vec<u8>,
}

struct ReadyFrame {
    frame: Frame,
    ready_at: Instant,
    spread_us: u64,
}

/// Compact per-fragment bitset with zero heap allocation for frames up to 64 fragments.
struct FragBitset {
    inline: u64,
    extra: Vec<u64>,
}

impl FragBitset {
    fn new() -> Self {
        Self { inline: 0, extra: Vec::new() }
    }

    fn contains(&self, idx: usize) -> bool {
        if idx < 64 {
            (self.inline & (1u64 << idx)) != 0
        } else {
            let shifted = idx - 64;
            let word = shifted / 64;
            let bit = shifted % 64;
            self.extra.get(word).is_some_and(|w| (w & (1u64 << bit)) != 0)
        }
    }

    fn insert(&mut self, idx: usize) {
        if idx < 64 {
            self.inline |= 1u64 << idx;
        } else {
            let shifted = idx - 64;
            let word = shifted / 64;
            let bit = shifted % 64;
            if self.extra.len() <= word {
                self.extra.resize(word + 1, 0);
            }
            self.extra[word] |= 1u64 << bit;
        }
    }
}

struct Partial {
    key: bool,
    recovery: bool,
    capture_us: u64,
    count: usize,
    first_seen: Instant,
    last_seen: Instant,
    max_index_seen: Option<usize>,
    parts: BTreeMap<usize, Vec<u8>>,
    nacked: FragBitset,
    bytes: usize,
    /// The parity that has come for this frame, one per group/lane.
    parity: Vec<Group>,
}

impl Partial {
    fn new(key: bool, recovery: bool, capture_us: u64, count: usize, first_seen: Instant) -> Self {
        Self {
            key,
            recovery,
            capture_us,
            count,
            first_seen,
            last_seen: first_seen,
            max_index_seen: None,
            parts: BTreeMap::new(),
            nacked: FragBitset::new(),
            bytes: 0,
            parity: Vec::new(),
        }
    }

    /// Rebuild every fragment that is the only one missing from a group whose parity is in.
    /// Returns `(rebuilt_count, bytes_delta)`.
    fn repair(&mut self) -> (u64, isize) {
        let count = self.count;
        let mut rebuilt = 0u64;
        let mut delta: isize = 0;
        loop {
            let mut progress = false;
            let mut i = 0;
            while i < self.parity.len() {
                let g = &self.parity[i];
                let mut missing_idx = None;
                let mut missing_count = 0usize;
                for j in 0..g.n {
                    let k = g.first + j * g.stride;
                    if !self.parts.contains_key(&k) {
                        missing_idx = Some(k);
                        missing_count += 1;
                        if missing_count > 1 {
                            break;
                        }
                    }
                }
                if missing_count == 0 {
                    // Nothing more to be had from it.
                    let removed = self.parity.swap_remove(i);
                    self.bytes = self.bytes.saturating_sub(removed.data.len());
                    delta -= removed.data.len() as isize;
                    continue;
                }
                if missing_count == 1 {
                    let m = missing_idx.unwrap();
                    let x_len = g.data.len();
                    let (len, fits) = match g.len_mode {
                        ParityLen::LegacyLastLen(last_len) => {
                            let len = if m == count - 1 { last_len } else { x_len };
                            let fits = len <= x_len
                                && (0..g.n)
                                    .map(|j| g.first + j * g.stride)
                                    .filter(|&k| k != m)
                                    .all(|k| self.parts.get(&k).is_some_and(|p| p.len() <= x_len));
                            (len, fits)
                        }
                        ParityLen::XorLen(xor_len) => {
                            let mut missing_len = xor_len;
                            let mut ok = true;
                            for j in 0..g.n {
                                let k = g.first + j * g.stride;
                                if k == m {
                                    continue;
                                }
                                match self.parts.get(&k) {
                                    Some(p) if p.len() <= x_len && p.len() <= u16::MAX as usize => {
                                        missing_len ^= p.len() as u16;
                                    }
                                    _ => {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                            let len = missing_len as usize;
                            (len, ok && len <= x_len)
                        }
                    };
                    if fits {
                        let mut x = g.data.clone();
                        for j in 0..g.n {
                            let k = g.first + j * g.stride;
                            if k == m {
                                continue;
                            }
                            for (a, b) in x.iter_mut().zip(self.parts.get(&k).unwrap()) {
                                *a ^= b;
                            }
                        }
                        x.truncate(len);
                        let added = x.len();
                        self.parts.insert(m, x);
                        self.bytes += added;
                        delta += added as isize;
                        rebuilt += 1;
                        progress = true;
                    }
                    let removed = self.parity.swap_remove(i);
                    self.bytes = self.bytes.saturating_sub(removed.data.len());
                    delta -= removed.data.len() as isize;
                    continue;
                }
                i += 1;
            }
            if !progress {
                break;
            }
        }
        (rebuilt, delta)
    }
}

/// Puts fragments back into frames. Frames come out in order; when `reorder_grace` is zero
/// (default), a frame still incomplete when a later one completes is given up immediately. When
/// `reorder_grace` is non-zero, completed newer frames wait briefly in a bounded queue so late
/// fragments or interleaved parity can rescue an older frame in order.
pub struct Reassembler {
    kind: u8,
    epoch: u16,
    partial: BTreeMap<u32, Partial>,
    ready_queue: BTreeMap<u32, ReadyFrame>,
    pending_out: VecDeque<Frame>,
    buffered_bytes: usize,
    /// The number after the last frame delivered or given up.
    next: u32,
    /// Frames given up since the last call to [`Self::take_lost`]: the first and last.
    lost: Option<(u32, u32)>,
    /// Something of this epoch has arrived: losses count from the first frame seen, not from 0.
    /// (A device that joins another's session comes in at the lead's frame numbers: the frames
    /// before it came weren't lost to it, and 464 of them were counted so on 2026-11-20.)
    begun: bool,
    reorder_grace: Duration,
    stats: ReassemblerStats,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::of(KIND_VIDEO)
    }
}

impl Reassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// For another stream in the picture's layout (the device's camera).
    pub fn of(kind: u8) -> Self {
        Self {
            kind,
            epoch: 0,
            partial: BTreeMap::new(),
            ready_queue: BTreeMap::new(),
            pending_out: VecDeque::new(),
            buffered_bytes: 0,
            next: 0,
            lost: None,
            begun: false,
            reorder_grace: Duration::ZERO,
            stats: ReassemblerStats::default(),
        }
    }

    /// The epoch being put together.
    pub fn epoch(&self) -> u16 {
        self.epoch
    }

    /// Configure how long a completed newer frame waits for an older incomplete frame before
    /// evicting it. Defaults to [`Duration::ZERO`] (immediate eviction).
    pub fn set_reorder_grace(&mut self, grace: Duration) {
        self.reorder_grace = grace;
    }

    /// Current reorder grace window.
    pub fn reorder_grace(&self) -> Duration {
        self.reorder_grace
    }

    /// Cumulative diagnostics for parity repairs, reorder rescues/evictions, and jitter.
    pub fn stats(&self) -> ReassemblerStats {
        self.stats
    }

    /// Earliest instant at which a frame held in the reorder queue expires, if any.
    pub fn next_expiry(&self) -> Option<Instant> {
        self.ready_queue.values().map(|r| r.ready_at + self.reorder_grace).min()
    }

    /// Start a new epoch: everything pending is dropped.
    pub fn reset(&mut self, epoch: u16) {
        self.epoch = epoch;
        self.partial.clear();
        self.ready_queue.clear();
        self.pending_out.clear();
        self.buffered_bytes = 0;
        self.next = 0;
        self.lost = None;
        self.begun = false;
    }

    /// The frames given up since this was last asked, as the first and last of them.
    pub fn take_lost(&mut self) -> Option<(u32, u32)> {
        self.lost.take()
    }

    /// How many fragments have been rebuilt from parity (they would each have cost a frame).
    pub fn repaired(&self) -> u64 {
        self.stats.repaired
    }

    fn record_lost(&mut self, first: u32, last: u32, out: &mut PushOutcome) {
        self.lost = Some((self.lost.map_or(first, |(f, _)| f), last));
        out.missed = Some((out.missed.map_or(first, |(f, _)| f), last));
    }

    fn drain_contiguous_ready(&mut self, out: &mut PushOutcome) {
        while let Some(ready) = self.ready_queue.remove(&self.next) {
            self.buffered_bytes = self.buffered_bytes.saturating_sub(ready.frame.data.len());
            self.stats.last_fragment_spread_us = ready.spread_us;
            let num = ready.frame.number;
            out.frames.push(ready.frame);
            self.next = num.saturating_add(1);
        }
    }

    fn release_oldest_ready(&mut self, out: &mut PushOutcome) {
        let Some((&oldest_ready, _)) = self.ready_queue.first_key_value() else { return };
        let mut dropped_bytes = 0usize;
        self.partial.retain(|&n, part| {
            if n >= oldest_ready {
                true
            } else {
                dropped_bytes += part.bytes;
                false
            }
        });
        self.buffered_bytes = self.buffered_bytes.saturating_sub(dropped_bytes);
        if oldest_ready > self.next {
            self.stats.reorder_evicted += (oldest_ready - self.next) as u64;
            self.record_lost(self.next, oldest_ready - 1, out);
            self.next = oldest_ready;
        }
        self.drain_contiguous_ready(out);
    }

    fn flush_expired_into(&mut self, now: Instant, out: &mut PushOutcome) {
        while self.ready_queue.values().any(|r| now.saturating_duration_since(r.ready_at) >= self.reorder_grace) {
            self.release_oldest_ready(out);
        }
    }

    fn evict_oldest_into(&mut self, out: &mut PushOutcome) {
        let oldest_partial = self.partial.first_key_value().map(|(&k, _)| k);
        let oldest_ready = self.ready_queue.first_key_value().map(|(&k, _)| k);
        match (oldest_partial, oldest_ready) {
            (Some(p), Some(r)) if r < p => {
                self.release_oldest_ready(out);
            }
            (None, Some(_)) => {
                self.release_oldest_ready(out);
            }
            (Some(oldest_frame), _) => {
                if let Some(removed) = self.partial.remove(&oldest_frame) {
                    self.buffered_bytes = self.buffered_bytes.saturating_sub(removed.bytes);
                }
                if oldest_frame >= self.next {
                    self.record_lost(self.next, oldest_frame, out);
                    self.next = oldest_frame.saturating_add(1);
                    self.drain_contiguous_ready(out);
                }
            }
            (None, None) => {}
        }
    }

    /// Evict any incomplete older frames whose reorder grace window has elapsed by `now`, and
    /// return newly unblocked frames in ascending frame-number order.
    pub fn drain_expired(&mut self, now: Instant) -> Vec<Frame> {
        self.drain_expired_outcome(now).frames
    }

    /// As [`Self::drain_expired`], also returning any newly missed frame range.
    pub fn drain_expired_outcome(&mut self, now: Instant) -> PushOutcome {
        let mut out = PushOutcome::default();
        while let Some(f) = self.pending_out.pop_front() {
            out.frames.push(f);
        }
        self.flush_expired_into(now, &mut out);
        out
    }

    /// Take in one datagram; returns a frame if this completed one. Parity datagrams
    /// ([`KIND_PARITY`] or [`KIND_PARITY_INTERLEAVED`], for the picture's reassembler only) that
    /// are malformed or don't fit the frame they name are ignored.
    pub fn push(&mut self, datagram: &[u8]) -> Result<Option<Frame>, Error> {
        let outcome = self.push_at(datagram, Instant::now())?;
        self.pending_out.extend(outcome.frames);
        Ok(self.pending_out.pop_front())
    }

    /// Take in one datagram at timestamp `now`. Returns any frames that became deliverable in
    /// ascending order (plus any newly missed range).
    pub fn push_at(&mut self, datagram: &[u8], now: Instant) -> Result<PushOutcome, Error> {
        let mut out = PushOutcome::default();
        while let Some(f) = self.pending_out.pop_front() {
            out.frames.push(f);
        }

        if self.kind == KIND_VIDEO && datagram.first() == Some(&KIND_PARITY) {
            self.flush_expired_into(now, &mut out);
            if let Ok((p, data)) = Parity::parse(datagram) {
                self.push_parity_group(
                    p.epoch,
                    p.frame,
                    p.key,
                    p.recovery,
                    p.capture_us,
                    p.count as usize,
                    Group {
                        first: p.first as usize,
                        stride: 1,
                        n: p.n as usize,
                        len_mode: ParityLen::LegacyLastLen(p.last_len as usize),
                        data: data.to_vec(),
                    },
                    now,
                    &mut out,
                );
            }
            return Ok(out);
        }

        if self.kind == KIND_VIDEO && datagram.first() == Some(&KIND_PARITY_INTERLEAVED) {
            self.flush_expired_into(now, &mut out);
            if let Ok((p, data)) = InterleavedParity::parse(datagram) {
                self.push_parity_group(
                    p.epoch,
                    p.frame,
                    p.key,
                    p.recovery,
                    p.capture_us,
                    p.frag_count as usize,
                    Group {
                        first: p.group_start as usize,
                        stride: p.stride as usize,
                        n: p.group_len as usize,
                        len_mode: ParityLen::XorLen(p.xor_len),
                        data: data.to_vec(),
                    },
                    now,
                    &mut out,
                );
            }
            return Ok(out);
        }

        let (f, payload) = Fragment::parse_as(self.kind, datagram)?;
        if f.count as usize > MAX_FRAGMENTS_PER_FRAME {
            return Err(Error::Truncated("fragment count exceeds limit"));
        }
        if f.epoch == self.epoch
            && let Some(p) = self.partial.get(&f.frame)
            && p.count != f.count as usize
        {
            return Err(Error::Truncated("fragment count changed within a frame"));
        }

        self.flush_expired_into(now, &mut out);

        if f.epoch == self.epoch && !self.begun {
            self.begun = true;
            self.next = f.frame;
        }
        if f.epoch != self.epoch || f.frame < self.next || self.ready_queue.contains_key(&f.frame) {
            return Ok(out);
        }
        if !self.partial.contains_key(&f.frame) {
            while self.partial.len() >= MAX_PARTIAL_FRAMES {
                self.evict_oldest_into(&mut out);
            }
        }
        while self.buffered_bytes.saturating_add(payload.len()) > MAX_BUFFERED_BYTES
            && (!self.partial.is_empty() || !self.ready_queue.is_empty())
        {
            if self.ready_queue.is_empty() && self.partial.len() == 1 && self.partial.contains_key(&f.frame) {
                return Ok(out);
            }
            self.evict_oldest_into(&mut out);
        }
        if self.buffered_bytes.saturating_add(payload.len()) > MAX_BUFFERED_BYTES {
            return Ok(out);
        }
        // Eviction above may have advanced `self.next` past `f.frame`.
        if f.frame < self.next || self.ready_queue.contains_key(&f.frame) {
            return Ok(out);
        }
        let p = self
            .partial
            .entry(f.frame)
            .or_insert_with(|| Partial::new(f.key, f.recovery, f.capture_us, f.count as usize, now));
        if p.count != f.count as usize {
            return Err(Error::Truncated("fragment count changed within a frame"));
        }
        let idx = f.index as usize;
        if let std::collections::btree_map::Entry::Vacant(e) = p.parts.entry(idx) {
            if let Some(max_seen) = p.max_index_seen {
                if idx < max_seen {
                    self.stats.ooo_packets += 1;
                } else {
                    p.max_index_seen = Some(idx);
                }
            } else {
                p.max_index_seen = Some(idx);
            }
            if p.nacked.contains(idx) {
                self.stats.nack_repaired += 1;
            }
            p.last_seen = p.last_seen.max(now);
            e.insert(payload.to_vec());
            p.bytes += payload.len();
            self.buffered_bytes += payload.len();
        }
        self.complete(f.frame, now, &mut out);
        Ok(out)
    }

    /// Detect missing fragments in active partial frames eligible for selective retransmission
    /// ([`crate::media::NackDatagram`]).
    ///
    /// Each missing fragment index is requested at most once per frame to prevent NACK storms.
    /// Single-fragment frames and frames missing more than `max_missing_per_frame` fragments are
    /// skipped so severe loss defers to `KIND_LOST` / LTR recovery.
    ///
    /// A missing fragment `idx` becomes eligible once either:
    /// - a higher-index fragment has already arrived (`idx < highest_seen_index`) and at least
    ///   `min_age` has elapsed since `first_seen`, or
    /// - at least `min_age` has elapsed since `last_seen` (tail fragment loss).
    pub fn collect_nacks(
        &mut self,
        now: Instant,
        min_age: Duration,
        max_missing_per_frame: usize,
    ) -> Vec<crate::media::NackDatagram> {
        use crate::media::NackDatagram;

        let mut out = Vec::new();
        if max_missing_per_frame == 0 {
            return out;
        }

        let epoch = self.epoch;
        for (&frame_num, p) in &mut self.partial {
            if p.count <= 1 {
                continue;
            }
            let missing_count = p.count.saturating_sub(p.parts.len());
            if missing_count == 0 || missing_count > max_missing_per_frame {
                continue;
            }

            let age_first_ok = now.saturating_duration_since(p.first_seen) >= min_age;
            let age_last_ok = now.saturating_duration_since(p.last_seen) >= min_age;
            let eligible_limit = if age_last_ok {
                p.count
            } else if age_first_ok {
                p.max_index_seen.unwrap_or(0)
            } else {
                0
            };
            if eligible_limit == 0 {
                continue;
            }

            let frag_count = p.count as u16;
            let mut cur_base: Option<u16> = None;
            let mut cur_mask: u64 = 0;

            let mut push_candidate = |idx: usize, nacked: &mut FragBitset, nack_sent: &mut u64| {
                if nacked.contains(idx) {
                    return;
                }
                nacked.insert(idx);
                let idx_u16 = idx as u16;
                match cur_base {
                    Some(base) if idx_u16 - base < 64 => {
                        cur_mask |= 1u64 << (idx_u16 - base);
                    }
                    Some(base) => {
                        out.push(NackDatagram {
                            epoch,
                            frame: frame_num,
                            base_index: base,
                            frag_count,
                            missing_mask: cur_mask,
                        });
                        *nack_sent += 1;
                        cur_base = Some(idx_u16);
                        cur_mask = 1u64;
                    }
                    None => {
                        cur_base = Some(idx_u16);
                        cur_mask = 1u64;
                    }
                }
            };

            let mut expected = 0usize;
            for &present in p.parts.keys() {
                if expected >= eligible_limit {
                    break;
                }
                let gap_end = present.min(eligible_limit);
                for idx in expected..gap_end {
                    push_candidate(idx, &mut p.nacked, &mut self.stats.nack_sent);
                }
                expected = present + 1;
            }
            if expected < eligible_limit {
                for idx in expected..eligible_limit {
                    push_candidate(idx, &mut p.nacked, &mut self.stats.nack_sent);
                }
            }

            if let Some(base) = cur_base {
                out.push(NackDatagram {
                    epoch,
                    frame: frame_num,
                    base_index: base,
                    frag_count,
                    missing_mask: cur_mask,
                });
                self.stats.nack_sent += 1;
            }
        }

        out
    }

    #[allow(clippy::too_many_arguments)]
    fn push_parity_group(
        &mut self,
        epoch: u16,
        frame: u32,
        key: bool,
        recovery: bool,
        capture_us: u64,
        count: usize,
        group: Group,
        now: Instant,
        out: &mut PushOutcome,
    ) {
        if count > MAX_FRAGMENTS_PER_FRAME {
            return;
        }
        if epoch == self.epoch && !self.begun {
            self.begun = true;
            self.next = frame;
        }
        if epoch != self.epoch || frame < self.next || self.ready_queue.contains_key(&frame) {
            return;
        }
        let data_len = group.data.len();
        if !self.partial.contains_key(&frame) {
            while self.partial.len() >= MAX_PARTIAL_FRAMES {
                self.evict_oldest_into(out);
            }
        }
        while self.buffered_bytes.saturating_add(data_len) > MAX_BUFFERED_BYTES
            && (!self.partial.is_empty() || !self.ready_queue.is_empty())
        {
            if self.ready_queue.is_empty() && self.partial.len() == 1 && self.partial.contains_key(&frame) {
                return;
            }
            self.evict_oldest_into(out);
        }
        if self.buffered_bytes.saturating_add(data_len) > MAX_BUFFERED_BYTES
            || frame < self.next
            || self.ready_queue.contains_key(&frame)
        {
            return;
        }
        let part = self
            .partial
            .entry(frame)
            .or_insert_with(|| Partial::new(key, recovery, capture_us, count, now));
        if part.count != count
            || part.parity.len() >= part.count
            || part.parity.iter().any(|g| g.first == group.first && g.stride == group.stride && g.n == group.n)
        {
            return;
        }
        part.last_seen = part.last_seen.max(now);
        part.parity.push(group);
        part.bytes += data_len;
        self.buffered_bytes += data_len;
        self.complete(frame, now, out);
    }

    /// Mend what parity allows of `frame`, and deliver or enqueue it if it is whole.
    fn complete(&mut self, frame: u32, now: Instant, out: &mut PushOutcome) {
        let Some(p) = self.partial.get_mut(&frame) else { return };
        let (rebuilt, delta) = p.repair();
        self.stats.repaired += rebuilt;
        if delta >= 0 {
            self.buffered_bytes = self.buffered_bytes.saturating_add(delta as usize);
        } else {
            self.buffered_bytes = self.buffered_bytes.saturating_sub(delta.unsigned_abs());
        }
        if p.parts.len() < p.count {
            return;
        }
        let mut p = self.partial.remove(&frame).unwrap();
        self.buffered_bytes = self.buffered_bytes.saturating_sub(p.bytes);
        let spread_us = now.saturating_duration_since(p.first_seen).as_micros() as u64;
        let total_len: usize = p.parts.values().map(Vec::len).sum();
        let mut data = Vec::with_capacity(total_len);
        for i in 0..p.count {
            if let Some(part) = p.parts.remove(&i) {
                data.extend_from_slice(&part);
            }
        }
        let assembled = Frame { key: p.key, recovery: p.recovery, epoch: self.epoch, number: frame, capture_us: p.capture_us, data };

        if self.reorder_grace.is_zero() {
            // Anything older that is still incomplete is given up: later frames don't wait.
            let mut dropped_bytes = 0usize;
            self.partial.retain(|&n, part| {
                if n > frame {
                    true
                } else {
                    dropped_bytes += part.bytes;
                    false
                }
            });
            self.buffered_bytes = self.buffered_bytes.saturating_sub(dropped_bytes);
            if frame > self.next {
                self.record_lost(self.next, frame - 1, out);
            }
            self.next = frame.saturating_add(1);
            self.stats.last_fragment_spread_us = spread_us;
            out.frames.push(assembled);
            self.drain_contiguous_ready(out);
            return;
        }

        if frame < u32::MAX && self.ready_queue.range((frame + 1)..).next().is_some() {
            self.stats.reorder_saved += 1;
        }

        if frame == self.next {
            self.next = frame.saturating_add(1);
            self.stats.last_fragment_spread_us = spread_us;
            out.frames.push(assembled);
            self.drain_contiguous_ready(out);
        } else {
            self.buffered_bytes += assembled.data.len();
            self.ready_queue.insert(frame, ReadyFrame { frame: assembled, ready_at: now, spread_us });
            while self.ready_queue.len() > MAX_READY_FRAMES {
                self.release_oldest_ready(out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    #[test]
    fn cursor_datagram() {
        let c = CursorAt { epoch: 3, visible: true, x: 0.25, y: 0.5 };
        let d = c.write();
        assert_eq!(d, [2, 1, 3, 0, 0, 0, 0x80, 0x3e, 0, 0, 0, 0x3f]);
        assert_eq!(CursorAt::parse(&d).unwrap(), c);
        assert!(CursorAt::parse(&d[..5]).is_err());
    }

    #[test]
    fn cursor_feedback_layout_and_legacy_readers() {
        let c = CursorAt { epoch: 3, visible: false, x: 0.25, y: 0.5 };
        let seq = 0x04030201;
        let motion = 0x0c0b0a0908070605;
        let numbered = c.write_numbered(seq);
        assert_eq!(numbered[1], 2);
        assert_eq!(&numbered[CursorAt::LEN..], &[1, 2, 3, 4]);
        assert_eq!(CursorAt::parse_feedback(&c.write()).unwrap(), (c, None, None));
        assert_eq!(CursorAt::parse_feedback(&numbered).unwrap(), (c, Some(seq), None));
        let d = c.write_feedback(seq, Some(motion));
        assert_eq!(d[1], 6);
        assert_eq!(&d[CursorAt::LEN..], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(CursorAt::parse(&d).unwrap(), c);
        assert_eq!(CursorAt::parse_numbered(&d).unwrap(), (c, Some(seq)));
        assert_eq!(CursorAt::parse_feedback(&d).unwrap(), (c, Some(seq), Some(motion)));
    }

    #[test]
    fn cursor_feedback_requires_known_fields_and_ignores_extensions() {
        let c = CursorAt { epoch: 3, visible: true, x: 0.25, y: 0.5 };
        for mut d in [c.write(), c.write_numbered(1), c.write_feedback(1, Some(2))] {
            for n in 0..d.len() {
                assert!(CursorAt::parse_feedback(&d[..n]).is_err());
            }
            let known = CursorAt::parse_feedback(&d).unwrap();
            d[1] |= 0x80;
            assert_eq!(CursorAt::parse_feedback(&d).unwrap(), known);
            d.extend_from_slice(&[42, 99]);
            assert_eq!(CursorAt::parse_feedback(&d).unwrap(), known);
        }
        let mut d = c.write();
        d[1] |= 4; // Motion without a cursor sequence.
        d.extend_from_slice(&2_u64.to_le_bytes());
        assert!(CursorAt::parse_feedback(&d).is_err());
    }

    #[test]
    fn frame_timing_layout_and_validation() {
        let t = FrameTiming {
            epoch: 0x0102,
            number: 0x03040506,
            capture_us: 0x1112131415161718,
            encode_start_us: 0x2122232425262728,
            encode_end_us: 0x3132333435363738,
            send_us: 0x4142434445464748,
        };
        let mut d = t.write();
        assert_eq!(d, [
            10, 0, 2, 1, 6, 5, 4, 3,
            0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11,
            0x28, 0x27, 0x26, 0x25, 0x24, 0x23, 0x22, 0x21,
            0x38, 0x37, 0x36, 0x35, 0x34, 0x33, 0x32, 0x31,
            0x48, 0x47, 0x46, 0x45, 0x44, 0x43, 0x42, 0x41,
        ]);
        assert_eq!(FrameTiming::parse(&d).unwrap(), t);
        for n in 0..d.len() {
            assert!(FrameTiming::parse(&d[..n]).is_err());
        }
        d[0] = KIND_VIDEO;
        assert!(FrameTiming::parse(&d).is_err());
        d[0] = KIND_FRAME_TIMING;
        d[1] = 1;
        assert!(FrameTiming::parse(&d).is_err());
        d[1] = 0;
        d.push(0);
        assert!(FrameTiming::parse(&d).is_err());
        for bad in [
            FrameTiming { capture_us: t.encode_start_us + 1, ..t },
            FrameTiming { encode_end_us: t.encode_start_us - 1, ..t },
            FrameTiming { send_us: t.encode_end_us - 1, ..t },
        ] {
            assert!(matches!(FrameTiming::parse(&bad.write()), Err(Error::InvalidTiming)));
        }
    }

    #[test]
    fn header_layout() {
        let mut d = Vec::new();
        Fragment { key: true, recovery: false, epoch: 0x0102, frame: 0x03040506, index: 7, count: 9, capture_us: 0x1112131415161718 }.write(&mut d);
        assert_eq!(d, [1, 1, 2, 1, 6, 5, 4, 3, 7, 0, 9, 0, 0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11]);
        assert_eq!(d.len(), HEADER);
    }

    #[test]
    fn round_trip_in_any_order() {
        let frame = bytes(5000, 3);
        let mut parts = fragment(&frame, true, false, 0, 0, 42, 1200);
        assert_eq!(parts.len(), 5);
        assert!(parts.iter().all(|p| p.len() <= 1200));
        parts.reverse();
        let mut r = Reassembler::new();
        let mut out = None;
        for p in &parts {
            out = r.push(p).unwrap();
        }
        let f = out.unwrap();
        assert_eq!((f.key, f.number, f.capture_us), (true, 0, 42));
        assert_eq!(f.data, frame);
        assert_eq!(r.take_lost(), None);
    }

    #[test]
    fn an_incomplete_frame_is_given_up_when_a_later_one_completes() {
        let mut r = Reassembler::new();
        let a = fragment(&bytes(3000, 1), true, false, 0, 0, 0, 1200);
        let b = fragment(&bytes(3000, 2), false, false, 0, 1, 0, 1200);
        let c = fragment(&bytes(100, 3), false, true, 0, 2, 0, 1200);
        for p in &a {
            r.push(p).unwrap();
        }
        r.push(&b[0]).unwrap(); // the rest of b never arrives
        let got = r.push(&c[0]).unwrap().unwrap();
        assert_eq!((got.number, got.recovery), (2, true));
        assert_eq!(r.take_lost(), Some((1, 1)));
        // A late fragment of b is ignored.
        assert_eq!(r.push(&b[1]).unwrap(), None);
    }

    #[test]
    fn other_epochs_are_dropped() {
        let mut r = Reassembler::new();
        r.reset(2);
        let old = fragment(&bytes(10, 1), true, false, 1, 0, 0, 1200);
        assert_eq!(r.push(&old[0]).unwrap(), None);
        let new = fragment(&bytes(10, 1), true, false, 2, 0, 0, 1200);
        assert!(r.push(&new[0]).unwrap().is_some());
    }

    #[test]
    fn an_empty_frame_is_one_fragment() {
        assert_eq!(fragment(&[], false, false, 0, 0, 0, 1200).len(), 1);
    }

    /// A small deterministic generator, for loss patterns.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    #[test]
    fn parity_layout_and_sizes() {
        let frame = bytes(5000, 3);
        let ds = fragment_with_parity(&frame, true, false, 7, 9, 42, 1200, 3);
        // 5000 bytes in fragments of 1176: 5 of them, groups of 3 and 2, a parity after each.
        assert_eq!(ds.len(), 7);
        assert!(ds.iter().all(|d| d.len() <= 1200));
        assert_eq!(ds[3][0], KIND_PARITY);
        assert_eq!(ds[6][0], KIND_PARITY);
        let (p, x) = Parity::parse(&ds[3]).unwrap();
        assert_eq!((p.first, p.n, p.count, p.epoch, p.frame, p.capture_us, p.key), (0, 3, 5, 7, 9, 42, true));
        assert_eq!(x.len(), 1176);
        let (p, x) = Parity::parse(&ds[6]).unwrap();
        assert_eq!((p.first, p.n, p.last_len as usize), (3, 2, 5000 - 4 * 1176));
        assert_eq!(x.len(), 1176);
        // Fixed bytes of a header.
        let mut d = Vec::new();
        Parity { key: true, recovery: false, epoch: 0x0102, frame: 0x03040506, first: 7, count: 9, n: 2, last_len: 0x0a0b, capture_us: 0x1112131415161718 }.write(&mut d);
        assert_eq!(d, [7, 1, 2, 1, 6, 5, 4, 3, 7, 0, 9, 0, 2, 0, 0x0b, 0x0a, 0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11]);
        assert_eq!(d.len(), PARITY_HEADER);
    }

    /// Every datagram of each frame in random order, with chosen ones thrown away.
    fn run(frames: &[Vec<u8>], group: usize, shuffle: bool, keep: impl Fn(usize, &[u8]) -> bool, rng: &mut Rng) -> (Reassembler, Vec<Frame>) {
        let mut r = Reassembler::new();
        let mut out = Vec::new();
        for (n, f) in frames.iter().enumerate() {
            let mut ds = fragment_with_parity(f, n == 0, false, 0, n as u32, n as u64, 1200, group);
            // Shuffle (parity may come before or after its data).
            for i in (1..ds.len()).rev().filter(|_| shuffle) {
                ds.swap(i, rng.next() as usize % (i + 1));
            }
            for d in &ds {
                if keep(n, d)
                    && let Some(f) = r.push(d).unwrap()
                {
                    out.push(f);
                }
            }
        }
        (r, out)
    }

    fn index_of(d: &[u8]) -> usize {
        u16::from_le_bytes([d[8], d[9]]) as usize
    }

    #[test]
    fn one_missing_fragment_per_group_is_rebuilt_byte_exact() {
        let mut rng = Rng(1);
        for round in 0..200 {
            let size = 1 + rng.next() as usize % 40_000;
            let group = 1 + rng.next() as usize % 12;
            let frames = vec![bytes(size, round as u8), bytes(1 + rng.next() as usize % 9000, 5)];
            // At most one data fragment gone from each group of the first frame.
            let count = fragment(&frames[0], true, false, 0, 0, 0, 1196).len();
            let mut dead = std::collections::HashSet::new();
            for g in (0..count).step_by(group) {
                let n = group.min(count - g);
                let pick = rng.next() as usize % (n + 1);
                if pick < n {
                    dead.insert(g + pick);
                }
            }
            for shuffle in [false, true] {
                let (r, got) = run(&frames, group, shuffle, |n, d| n != 0 || d[0] != KIND_VIDEO || !dead.contains(&index_of(d)), &mut rng);
                assert_eq!(got.len(), 2, "round {round}: size {size} group {group}");
                assert_eq!(got[0].data, frames[0], "round {round}");
                assert_eq!(got[1].data, frames[1]);
                // (Parity that beats its data to it makes a late fragment look lost, and rebuilds it.)
                assert!(if shuffle { r.repaired() >= dead.len() as u64 } else { r.repaired() == dead.len() as u64 }, "round {round}");
            }
        }
    }

    #[test]
    fn two_missing_in_a_group_are_never_made_up() {
        let mut rng = Rng(7);
        for round in 0..200 {
            let frames = vec![bytes(30_000, round as u8), bytes(500, 1)];
            let group = 4 + rng.next() as usize % 6;
            let (a, b) = (rng.next() as usize % group, rng.next() as usize % group);
            for shuffle in [false, true] {
                let (r, got) = run(&frames, group, shuffle, |n, d| n != 0 || d[0] != KIND_VIDEO || (index_of(d) != a && index_of(d) != b), &mut rng);
                if a == b {
                    assert_eq!(got[0].data, frames[0]);
                    assert!(r.repaired() >= 1);
                } else {
                    // Given up, not guessed at: the next frame comes, the first never does.
                    assert_eq!(got.len(), 1);
                    assert_eq!(got[0].data, frames[1]);
                }
            }
        }
    }

    #[test]
    fn parity_by_itself_rebuilds_a_whole_frame_of_one_fragment() {
        let f = bytes(300, 9);
        let ds = fragment_with_parity(&f, true, false, 0, 0, 77, 1200, 10);
        assert_eq!(ds.len(), 2);
        let mut r = Reassembler::new();
        let got = r.push(&ds[1]).unwrap().unwrap();
        assert_eq!((got.data, got.key, got.capture_us), (f, true, 77));
        assert_eq!(r.repaired(), 1);
    }

    #[test]
    fn parity_for_other_epochs_old_frames_and_duplicates_does_nothing() {
        let f = bytes(3000, 2);
        let ds = fragment_with_parity(&f, false, false, 3, 5, 0, 1200, 10);
        let mut r = Reassembler::new();
        r.reset(3);
        r.next = 6;
        r.begun = true;
        // An old frame.
        for d in &ds {
            assert!(r.push(d).unwrap().is_none());
        }
        assert!(r.partial.is_empty());
        r.reset(4);
        // Another epoch's.
        for d in &ds {
            assert!(r.push(d).unwrap().is_none());
        }
        assert!(r.partial.is_empty());
        // The same parity twice, and garbage in its place, leave the frame alone.
        r.reset(3);
        let (data, parity) = ds.split_at(ds.len() - 1);
        r.push(&parity[0]).unwrap();
        r.push(&parity[0]).unwrap();
        r.push(&parity[0][..10]).unwrap();
        let mut bad = parity[0].clone();
        bad[12] = 0; // a group of none
        assert!(r.push(&bad).unwrap().is_none());
        let mut out = None;
        for d in &data[1..] {
            out = r.push(d).unwrap();
        }
        assert_eq!(out.unwrap().data, f);
        assert_eq!(r.repaired(), 1);
    }

    #[test]
    fn a_given_up_frame_is_not_mended_late() {
        let a = fragment_with_parity(&bytes(3000, 1), true, false, 0, 0, 0, 1200, 10);
        let b = fragment_with_parity(&bytes(100, 2), false, false, 0, 1, 0, 1200, 10);
        let mut r = Reassembler::new();
        // Frame 0 loses most of it, frame 1 arrives: 0 is given up.
        r.push(&a[0]).unwrap();
        for d in &b {
            r.push(d).unwrap();
        }
        assert_eq!(r.take_lost(), Some((0, 0)));
        // Its parity turns up late: ignored, nothing comes out.
        assert!(r.push(a.last().unwrap()).unwrap().is_none());
        assert!(r.partial.is_empty());
    }

    #[test]
    fn reassembler_bounds_memory_and_clears_lost_on_reset() {
        let mut r = Reassembler::new();
        // Reject absurd fragment counts before allocating anything.
        let mut giant = Vec::new();
        Fragment { key: true, recovery: false, epoch: 0, frame: 0, index: 0, count: 65_535, capture_us: 0 }.write(&mut giant);
        assert!(r.push(&giant).is_err());
        assert!(r.partial.is_empty());

        // Partial frames are capped to MAX_PARTIAL_FRAMES and oldest are evicted cleanly.
        for frame in 0..40u32 {
            let mut d = Vec::new();
            Fragment { key: false, recovery: false, epoch: 0, frame, index: 0, count: 2, capture_us: 0 }.write(&mut d);
            d.extend_from_slice(&[1, 2, 3]);
            assert!(r.push(&d).unwrap().is_none());
        }
        assert!(r.partial.len() <= MAX_PARTIAL_FRAMES);
        assert!(r.take_lost().is_some());

        // Reset clears stale lost range from the old epoch.
        let mut d0 = Vec::new();
        Fragment { key: false, recovery: false, epoch: 0, frame: 100, index: 0, count: 2, capture_us: 0 }.write(&mut d0);
        let mut d1 = Vec::new();
        Fragment { key: false, recovery: false, epoch: 0, frame: 101, index: 0, count: 1, capture_us: 0 }.write(&mut d1);
        r.push(&d0).unwrap();
        r.push(&d1).unwrap();
        r.reset(1);
        assert_eq!(r.take_lost(), None);

        // u32::MAX frame completes without overflowing.
        let mut max_d = Vec::new();
        Fragment { key: true, recovery: false, epoch: 1, frame: u32::MAX, index: 0, count: 1, capture_us: 0 }.write(&mut max_d);
        max_d.extend_from_slice(&[9, 8]);
        let out = r.push(&max_d).unwrap().unwrap();
        assert_eq!(out.number, u32::MAX);
        assert_eq!(out.data, [9, 8]);
    }

    #[test]
    fn interleaved_parity_header_layout_and_validation() {
        let p = InterleavedParity {
            key: true,
            recovery: true,
            stride: 4,
            epoch: 0x0102,
            frame: 0x03040506,
            lane: 3,
            group_start: 43,
            group_len: 10,
            frag_count: 80,
            xor_len: 0x0498,
            capture_us: 0x1112131415161718,
        };
        let mut wire = Vec::new();
        p.write(&mut wire);
        assert_eq!(wire.len(), INTERLEAVED_PARITY_HEADER);
        assert_eq!(wire[0], KIND_PARITY_INTERLEAVED);
        assert_eq!(wire[1], FLAG_KEY | FLAG_RECOVERY);
        assert_eq!(&wire[2..4], &0x0102u16.to_le_bytes());
        assert_eq!(&wire[4..8], &0x03040506u32.to_le_bytes());
        wire.extend_from_slice(&[0xAA, 0xBB, 0xCC]);

        let (parsed, payload) = InterleavedParity::parse(&wire).unwrap();
        assert_eq!(parsed, p);
        assert_eq!(payload, &[0xAA, 0xBB, 0xCC]);

        // Truncation and wrong kind are rejected.
        for n in 0..INTERLEAVED_PARITY_HEADER {
            assert!(InterleavedParity::parse(&wire[..n]).is_err());
        }
        let mut bad = wire.clone();
        bad[0] = KIND_PARITY;
        assert!(InterleavedParity::parse(&bad).is_err());

        // Invalid stride (0, 9), lane >= stride, group_len == 0, frag_count == 0, index overflow.
        for mutate in [
            |b: &mut [u8]| b[13] = 0x00,             // stride = 0
            |b: &mut [u8]| b[13] = 0x09,             // stride = 9 > MAX_INTERLEAVED_STRIDE
            |b: &mut [u8]| b[13] = (4 << 4) | 4,     // lane 4 >= stride 4
            |b: &mut [u8]| b[12] = 0,                // group_len = 0
            |b: &mut [u8]| { b[10] = 0; b[11] = 0; },// frag_count = 0
            |b: &mut [u8]| {                         // 43 + 9*4 = 79 >= frag_count 79
                b[10..12].copy_from_slice(&79u16.to_le_bytes());
            },
        ] {
            let mut b = wire.clone();
            mutate(&mut b);
            assert!(InterleavedParity::parse(&b).is_err());
        }
    }

    #[test]
    fn interleaved_fec_repairs_every_4_packet_burst_in_40_fragment_frame() {
        let max = 1200;
        let payload_per_frag = parity_cut(max) - HEADER; // 1176
        // 39 full fragments + 1 short tail fragment = 40 fragments total.
        let frame_len = 39 * payload_per_frag + 317;
        let frame = Frame {
            key: true,
            recovery: false,
            epoch: 2,
            number: 7,
            capture_us: 99_000,
            data: bytes(frame_len, 11),
        };
        let packets = fragment_with_interleaved_parity(max, &frame, 4, 10);
        assert_eq!(packets.len(), 44); // 40 data + 4 interleaved parity
        assert!(packets.iter().all(|d| d.len() <= max));
        assert_eq!(packets.iter().filter(|d| d[0] == KIND_VIDEO).count(), 40);
        assert_eq!(packets.iter().filter(|d| d[0] == KIND_PARITY_INTERLEAVED).count(), 4);

        // Losing ANY 4 consecutive packets anywhere in the 44-packet block repairs 100% bit-exact.
        for drop_start in 0..=packets.len() - 4 {
            let mut r = Reassembler::new();
            r.reset(frame.epoch);
            let mut got = None;
            for (i, d) in packets.iter().enumerate() {
                if (drop_start..drop_start + 4).contains(&i) {
                    continue;
                }
                if let Some(f) = r.push(d).unwrap() {
                    got = Some(f);
                }
            }
            let got = got.unwrap_or_else(|| panic!("failed to repair 4-packet burst at {drop_start}"));
            assert_eq!(got, frame, "mismatch for burst at {drop_start}");
            assert_eq!(r.take_lost(), None);
            assert_eq!(r.buffered_bytes, 0);
            let expected_data_dropped = (drop_start..drop_start + 4).filter(|&i| packets[i][0] == KIND_VIDEO).count() as u64;
            assert_eq!(r.repaired(), expected_data_dropped);
        }
    }

    #[test]
    fn interleaved_fec_small_frames_and_trailing_partial_blocks() {
        let max = 1200;
        let payload_per_frag = parity_cut(max) - HEADER;

        // Empty frame (1 empty fragment) + small frames of 1, 2, 3, 5 fragments.
        for (size, expected_frags, expected_parity) in [
            (0usize, 1usize, 1usize),
            (300, 1, 1),
            (payload_per_frag + 100, 2, 2),
            (2 * payload_per_frag + 250, 3, 3),
            (4 * payload_per_frag + 50, 5, 4),
        ] {
            let frame = Frame {
                key: true,
                recovery: true,
                epoch: 1,
                number: 10,
                capture_us: 12345,
                data: bytes(size, expected_frags as u8),
            };
            let packets = fragment_with_interleaved_parity(max, &frame, 4, 10);
            assert_eq!(packets.len(), expected_frags + expected_parity, "size={size}");
            assert!(packets.iter().all(|d| d.len() <= max));
            let eff_stride = expected_parity;
            for drop_start in 0..=packets.len() - eff_stride {
                let mut r = Reassembler::new();
                r.reset(frame.epoch);
                let mut got = None;
                for (i, d) in packets.iter().enumerate() {
                    if (drop_start..drop_start + eff_stride).contains(&i) {
                        continue;
                    }
                    if let Some(f) = r.push(d).unwrap() {
                        got = Some(f);
                    }
                }
                let got = got.unwrap_or_else(|| panic!("size={size} burst={drop_start} failed"));
                assert_eq!(got, frame);
                assert_eq!(r.buffered_bytes, 0);
            }
        }

        // Trailing partial blocks: 43 fragments (40 + 3) and 45 fragments (40 + 5).
        for (extra_frags, tail_len, expected_tail_parity) in [(3usize, 199usize, 3usize), (5, 777, 4)] {
            let total_frags = 40 + extra_frags;
            let frame = Frame {
                key: false,
                recovery: false,
                epoch: 3,
                number: 42,
                capture_us: 555_555,
                data: bytes((total_frags - 1) * payload_per_frag + tail_len, 21),
            };
            let packets = fragment_with_interleaved_parity(max, &frame, 4, 10);
            assert_eq!(packets.len(), total_frags + 4 + expected_tail_parity);
            assert!(packets.iter().all(|d| d.len() <= max));

            // Every burst up to `min(4, expected_tail_parity)` repairs anywhere in the stream,
            // including across the block 0 -> block 1 boundary.
            let burst = expected_tail_parity.min(4);
            for drop_start in 0..=packets.len() - burst {
                let mut r = Reassembler::new();
                r.reset(frame.epoch);
                let mut got = None;
                for (i, d) in packets.iter().enumerate() {
                    if (drop_start..drop_start + burst).contains(&i) {
                        continue;
                    }
                    if let Some(f) = r.push(d).unwrap() {
                        got = Some(f);
                    }
                }
                assert_eq!(got.unwrap(), frame, "extra_frags={extra_frags} drop_start={drop_start}");
                assert_eq!(r.buffered_bytes, 0);
            }
        }
    }

    #[test]
    fn interleaved_fec_5_packet_burst_cleanly_fails_without_panic() {
        let max = 1200;
        let payload_per_frag = parity_cut(max) - HEADER;
        let frame0 = Frame {
            key: true,
            recovery: false,
            epoch: 0,
            number: 0,
            capture_us: 1000,
            data: bytes(39 * payload_per_frag + 400, 3),
        };
        let frame1 = Frame {
            key: false,
            recovery: true,
            epoch: 0,
            number: 1,
            capture_us: 2000,
            data: bytes(900, 4),
        };
        let p0 = fragment_with_interleaved_parity(max, &frame0, 4, 10);
        let p1 = fragment_with_interleaved_parity(max, &frame1, 4, 10);

        let mut r = Reassembler::new();
        // Drop 5 consecutive data fragments (10..15): lane 2 loses both 10 and 14.
        for (i, d) in p0.iter().enumerate() {
            if (10..15).contains(&i) {
                continue;
            }
            assert!(r.push(d).unwrap().is_none());
        }
        // Lanes 0, 1, 3 each repaired 1 fragment; lane 2 could not repair 2 missing fragments.
        assert_eq!(r.repaired(), 3);

        // Next frame arrives and delivers cleanly while frame 0 is reported lost.
        let mut out = None;
        for d in &p1 {
            if let Some(f) = r.push(d).unwrap() {
                out = Some(f);
            }
        }
        assert_eq!(out, Some(frame1));
        assert_eq!(r.take_lost(), Some((0, 0)));
        assert_eq!(r.buffered_bytes, 0);
    }

    #[test]
    fn interleaved_fec_handles_shuffled_duplicates_and_malformed() {
        let max = 1200;
        let mut rng = Rng(0x5EED);
        let frame = Frame {
            key: true,
            recovery: false,
            epoch: 5,
            number: 12,
            capture_us: 77_000,
            data: bytes(25_000, 9),
        };
        let mut packets = fragment_with_interleaved_parity(max, &frame, 4, 10);
        // Drop 4 consecutive data packets [4, 5, 6, 7], then shuffle all remaining packets.
        packets.drain(4..8);
        for i in (1..packets.len()).rev() {
            let j = rng.next() as usize % (i + 1);
            packets.swap(i, j);
        }

        let mut r = Reassembler::new();
        r.reset(5);
        // Feed malformed interleaved parity packets first: must be ignored without error.
        assert!(r.push(&[KIND_PARITY_INTERLEAVED]).unwrap().is_none());
        assert!(r.push(&[KIND_PARITY_INTERLEAVED; 24]).unwrap().is_none());

        let mut got = None;
        for d in &packets {
            if let Some(f) = r.push(d).unwrap() {
                got = Some(f);
            }
            // Feeding a duplicate must never corrupt state.
            let _ = r.push(d).unwrap();
        }
        assert_eq!(got, Some(frame));
        assert_eq!(r.buffered_bytes, 0);
    }

    #[test]
    fn reorder_grace_rescues_late_frame_with_data_and_parity() {
        let t0 = Instant::now();
        let f0 = Frame { key: true, recovery: false, epoch: 0, number: 0, capture_us: 100, data: bytes(3000, 1) };
        let f1 = Frame { key: false, recovery: false, epoch: 0, number: 1, capture_us: 200, data: bytes(500, 2) };
        let p0 = fragment(&f0.data, f0.key, f0.recovery, f0.epoch, f0.number, f0.capture_us, 1200);
        let p1 = fragment(&f1.data, f1.key, f1.recovery, f1.epoch, f1.number, f1.capture_us, 1200);
        assert_eq!(p0.len(), 3);
        assert_eq!(p1.len(), 1);

        // Case 1: N+1 finishes 2 ms before N's last data fragment -> BOTH deliver in order.
        let mut r = Reassembler::new();
        r.set_reorder_grace(Duration::from_millis(5));
        assert_eq!(r.reorder_grace(), Duration::from_millis(5));

        assert!(r.push_at(&p0[0], t0).unwrap().frames.is_empty());
        assert!(r.push_at(&p0[1], t0 + Duration::from_micros(500)).unwrap().frames.is_empty());
        // Frame 1 completes before frame 0's last fragment.
        let out1 = r.push_at(&p1[0], t0 + Duration::from_millis(1)).unwrap();
        assert!(out1.frames.is_empty());
        assert_eq!(out1.missed, None);
        assert_eq!(r.next_expiry(), Some(t0 + Duration::from_millis(6)));

        // Frame 0's last fragment arrives 2 ms after frame 1 completed (within 5 ms grace).
        let out2 = r.push_at(&p0[2], t0 + Duration::from_millis(3)).unwrap();
        assert_eq!(out2.frames, vec![f0.clone(), f1.clone()]);
        assert_eq!(out2.missed, None);
        assert_eq!(r.take_lost(), None);
        assert_eq!(r.stats().reorder_saved, 1);
        assert_eq!(r.stats().reorder_evicted, 0);
        assert_eq!(r.next_expiry(), None);
        assert_eq!(r.buffered_bytes, 0);

        // Case 2: N's last fragment is lost, but interleaved parity arrives 2 ms after N+1!
        let f2 = Frame { key: false, recovery: false, epoch: 0, number: 2, capture_us: 300, data: bytes(3000, 3) };
        let f3 = Frame { key: false, recovery: false, epoch: 0, number: 3, capture_us: 400, data: bytes(400, 4) };
        let p2 = fragment_with_interleaved_parity(1200, &f2, 2, 10);
        let p3 = fragment(&f3.data, f3.key, f3.recovery, f3.epoch, f3.number, f3.capture_us, 1200);
        // p2 has 3 data fragments [0, 1, 2] + 2 interleaved parity packets (lane 1 covers {1}, lane 0 covers {0, 2}).
        let t_base = t0 + Duration::from_millis(20);
        assert!(r.push_at(&p2[0], t_base).unwrap().frames.is_empty());
        assert!(r.push_at(&p2[1], t_base).unwrap().frames.is_empty());
        // Drop p2[2] (fragment 2, lane 0). Frame 3 arrives and is held.
        let hold = r.push_at(&p3[0], t_base + Duration::from_millis(1)).unwrap();
        assert!(hold.frames.is_empty());
        // Feed both parity packets 2 ms later: lane 0 repairs fragment 2 and rescues frame 2!
        let mut rescued = Vec::new();
        for d in &p2[3..] {
            let res = r.push_at(d, t_base + Duration::from_millis(3)).unwrap();
            assert_eq!(res.missed, None);
            rescued.extend(res.frames);
        }
        assert_eq!(rescued, vec![f2, f3]);
        assert_eq!(r.take_lost(), None);
        assert_eq!(r.stats().repaired, 1);
        assert_eq!(r.stats().reorder_saved, 2);
        assert_eq!(r.stats().reorder_evicted, 0);
        assert_eq!(r.buffered_bytes, 0);
    }

    #[test]
    fn reorder_grace_expires_and_drain_expired_emits_held_frame() {
        let t0 = Instant::now();
        let f0 = Frame { key: true, recovery: false, epoch: 0, number: 0, capture_us: 100, data: bytes(3000, 1) };
        let f1 = Frame { key: false, recovery: false, epoch: 0, number: 1, capture_us: 200, data: bytes(500, 2) };
        let p0 = fragment(&f0.data, f0.key, f0.recovery, f0.epoch, f0.number, f0.capture_us, 1200);
        let p1 = fragment(&f1.data, f1.key, f1.recovery, f1.epoch, f1.number, f1.capture_us, 1200);

        let mut r = Reassembler::new();
        r.set_reorder_grace(Duration::from_millis(5));

        assert!(r.push_at(&p0[0], t0).unwrap().frames.is_empty());
        assert!(r.push_at(&p1[0], t0 + Duration::from_millis(1)).unwrap().frames.is_empty());

        // Before 5 ms grace elapses: still held, nothing evicted.
        assert!(r.drain_expired(t0 + Duration::from_millis(5)).is_empty());
        assert_eq!(r.take_lost(), None);
        assert_eq!(r.stats().reorder_evicted, 0);

        // At exactly 5 ms after frame 1 became ready (t0 + 6ms): frame 0 evicted, frame 1 emitted.
        let drained = r.drain_expired(t0 + Duration::from_millis(6));
        assert_eq!(drained, vec![f1]);
        assert_eq!(r.take_lost(), Some((0, 0)));
        assert_eq!(r.stats().reorder_evicted, 1);
        assert_eq!(r.stats().reorder_saved, 0);
        assert_eq!(r.buffered_bytes, 0);

        // Late fragments of evicted frame 0 are ignored.
        let late = r.push_at(&p0[1], t0 + Duration::from_millis(7)).unwrap();
        assert!(late.frames.is_empty());
        assert_eq!(late.missed, None);
    }

    #[test]
    fn reorder_grace_ready_queue_overflow_ooo_and_spread_metrics() {
        let t0 = Instant::now();
        let mut r = Reassembler::new();
        r.set_reorder_grace(Duration::from_millis(50));

        // Verify out-of-order fragment counter and fragment spread timing on frame 0.
        let f0 = Frame { key: true, recovery: false, epoch: 0, number: 0, capture_us: 10, data: bytes(4500, 7) };
        let p0 = fragment(&f0.data, f0.key, f0.recovery, f0.epoch, f0.number, f0.capture_us, 1200);
        assert_eq!(p0.len(), 4);
        // Arrival order: 0, 3, 1 (ooo), 1 (dup, not ooo), 2 (ooo).
        assert!(r.push_at(&p0[0], t0).unwrap().frames.is_empty());
        assert!(r.push_at(&p0[3], t0 + Duration::from_micros(500)).unwrap().frames.is_empty());
        assert!(r.push_at(&p0[1], t0 + Duration::from_micros(900)).unwrap().frames.is_empty());
        assert!(r.push_at(&p0[1], t0 + Duration::from_micros(1000)).unwrap().frames.is_empty());
        let done0 = r.push_at(&p0[2], t0 + Duration::from_micros(1500)).unwrap();
        assert_eq!(done0.frames, vec![f0]);
        assert_eq!(r.stats().ooo_packets, 2);
        assert_eq!(r.stats().last_fragment_spread_us, 1500);

        // Now miss frame 1 and complete frames 2, 3, 4, 5, 6: queue cap (4) forces eviction of frame 1.
        let p1 = fragment(&bytes(3000, 1), false, false, 0, 1, 20, 1200);
        assert!(r.push_at(&p1[0], t0 + Duration::from_millis(2)).unwrap().frames.is_empty());
        for num in 2..=5u32 {
            let p = fragment(&bytes(100, num as u8), false, false, 0, num, num as u64 * 10, 1200);
            let res = r.push_at(&p[0], t0 + Duration::from_millis(3)).unwrap();
            assert!(res.frames.is_empty(), "frame {num} should be held within cap");
        }
        let p6 = fragment(&bytes(100, 6), false, false, 0, 6, 60, 1200);
        let overflow = r.push_at(&p6[0], t0 + Duration::from_millis(4)).unwrap();
        assert_eq!(overflow.missed, Some((1, 1)));
        assert_eq!(overflow.frames.iter().map(|f| f.number).collect::<Vec<_>>(), vec![2, 3, 4, 5, 6]);
        assert_eq!(r.take_lost(), Some((1, 1)));
        assert_eq!(r.stats().reorder_evicted, 1);
        assert_eq!(r.buffered_bytes, 0);
    }

    #[test]
    fn nack_5_packet_burst_repairs_bit_exact_without_duplicates() {
        let t0 = Instant::now();
        let max = 1200;
        let payload_per_frag = parity_cut(max) - HEADER; // 1176
        let frame = Frame {
            key: true,
            recovery: false,
            epoch: 3,
            number: 42,
            capture_us: 777_000,
            data: bytes(39 * payload_per_frag + 317, 17),
        };
        let parts = fragment(
            &frame.data,
            frame.key,
            frame.recovery,
            frame.epoch,
            frame.number,
            frame.capture_us,
            parity_cut(max),
        );
        assert_eq!(parts.len(), 40);

        let mut r = Reassembler::new();
        r.reset(frame.epoch);
        r.set_reorder_grace(Duration::from_millis(15));

        // Drop a 5-packet consecutive burst (indices 10..15), exceeding Stride-4 FEC.
        for (i, d) in parts.iter().enumerate() {
            if (10..15).contains(&i) {
                continue;
            }
            let out = r.push_at(d, t0).unwrap();
            assert!(out.frames.is_empty());
            assert_eq!(out.missed, None);
        }

        // Before min_age (2 ms): hold off so local FEC / 1 ms reordering gets first shot.
        assert!(r.collect_nacks(t0 + Duration::from_millis(1), Duration::from_millis(2), 6).is_empty());
        assert_eq!(r.stats().nack_sent, 0);

        // At min_age: emits one compact NackDatagram naming the exact 5 missing indices.
        let nacks = r.collect_nacks(t0 + Duration::from_millis(2), Duration::from_millis(2), 6);
        assert_eq!(nacks.len(), 1);
        let nack = nacks[0];
        assert_eq!(crate::media::NackDatagram::parse(&nack.write()), Some(nack));
        assert_eq!(nack.epoch, frame.epoch);
        assert_eq!(nack.frame, frame.number);
        assert_eq!(nack.base_index, 10);
        assert_eq!(nack.frag_count, 40);
        assert_eq!(nack.missing_indices().collect::<Vec<_>>(), vec![10, 11, 12, 13, 14]);
        assert_eq!(r.stats().nack_sent, 1);

        // Second call emits nothing (each missing index is requested at most once).
        assert!(r.collect_nacks(t0 + Duration::from_millis(3), Duration::from_millis(2), 6).is_empty());
        assert_eq!(r.stats().nack_sent, 1);

        // Feeding a duplicate of an already-present fragment must not touch nack_repaired.
        let dup_present = r.push_at(&parts[0], t0 + Duration::from_millis(4)).unwrap();
        assert!(dup_present.frames.is_empty());
        assert_eq!(r.stats().nack_repaired, 0);

        // Feed the 5 resent fragments (including a duplicate of fragment 10 before completion).
        for idx in [10usize, 10, 11, 12, 13] {
            let out = r.push_at(&parts[idx], t0 + Duration::from_millis(5)).unwrap();
            assert!(out.frames.is_empty());
            assert_eq!(out.missed, None);
        }
        assert_eq!(r.stats().nack_repaired, 4);

        let done = r.push_at(&parts[14], t0 + Duration::from_millis(5)).unwrap();
        assert_eq!(done.frames, vec![frame]);
        assert_eq!(done.missed, None);
        assert_eq!(r.take_lost(), None);
        assert_eq!(r.stats().nack_repaired, 5);
        assert_eq!(r.stats().nack_sent, 1);
        assert_eq!(r.buffered_bytes, 0);
    }

    #[test]
    fn nack_combines_with_stride4_interleaved_fec_on_5_packet_burst() {
        let t0 = Instant::now();
        let max = 1200;
        let payload_per_frag = parity_cut(max) - HEADER;
        let frame = Frame {
            key: false,
            recovery: false,
            epoch: 1,
            number: 9,
            capture_us: 123_456,
            data: bytes(39 * payload_per_frag + 250, 23),
        };
        let packets = fragment_with_interleaved_parity(max, &frame, 4, 10);
        assert_eq!(packets.len(), 44); // 40 data + 4 interleaved parity

        let mut r = Reassembler::new();
        r.reset(frame.epoch);

        // Drop 5 consecutive data fragments [10, 11, 12, 13, 14].
        // Stride-4 FEC repairs lanes 3, 0, 1 (fragments 11, 12, 13), leaving only 10 and 14 in lane 2.
        for (i, d) in packets.iter().enumerate() {
            if (10..15).contains(&i) {
                continue;
            }
            assert!(r.push_at(d, t0).unwrap().frames.is_empty());
        }
        assert_eq!(r.stats().repaired, 3);

        // NACK only asks for the 2 unrecoverable fragments (10 and 14).
        let nacks = r.collect_nacks(t0 + Duration::from_millis(2), Duration::from_millis(2), 6);
        assert_eq!(nacks.len(), 1);
        assert_eq!(nacks[0].missing_indices().collect::<Vec<_>>(), vec![10, 14]);
        assert_eq!(r.stats().nack_sent, 1);

        // Resending just fragment 10 lets lane-2 parity immediately rebuild fragment 14!
        let done = r.push_at(&packets[10], t0 + Duration::from_millis(6)).unwrap();
        assert_eq!(done.frames, vec![frame]);
        assert_eq!(done.missed, None);
        assert_eq!(r.stats().nack_repaired, 1);
        assert_eq!(r.stats().repaired, 4);
        assert_eq!(r.buffered_bytes, 0);
    }

    #[test]
    fn nack_defers_to_ltr_when_missing_exceeds_max_missing_per_frame() {
        let t0 = Instant::now();
        let frame = Frame {
            key: false,
            recovery: false,
            epoch: 2,
            number: 5,
            capture_us: 50_000,
            data: bytes(39 * 1176 + 100, 9),
        };
        let parts = fragment(&frame.data, frame.key, frame.recovery, frame.epoch, frame.number, frame.capture_us, 1196);
        assert_eq!(parts.len(), 40);

        let mut r = Reassembler::new();
        r.reset(frame.epoch);
        // Drop 12 fragments (indices 8..20).
        for (i, d) in parts.iter().enumerate() {
            if (8..20).contains(&i) {
                continue;
            }
            assert!(r.push_at(d, t0).unwrap().frames.is_empty());
        }

        // More than max_missing_per_frame (6) -> returns empty, deferring to KIND_LOST / LTR.
        assert!(r.collect_nacks(t0 + Duration::from_millis(5), Duration::from_millis(2), 6).is_empty());
        assert!(r.collect_nacks(t0 + Duration::from_millis(5), Duration::from_millis(2), 0).is_empty());
        assert_eq!(r.stats().nack_sent, 0);
    }

    #[test]
    fn nack_large_frame_splits_windows_for_distant_missing_indices() {
        let t0 = Instant::now();
        let payload_per_frag = 1176;
        let frame = Frame {
            key: true,
            recovery: false,
            epoch: 4,
            number: 100,
            capture_us: 900_000,
            data: bytes(119 * payload_per_frag + 512, 31),
        };
        let parts = fragment(
            &frame.data,
            frame.key,
            frame.recovery,
            frame.epoch,
            frame.number,
            frame.capture_us,
            HEADER + payload_per_frag,
        );
        assert_eq!(parts.len(), 120);

        let mut r = Reassembler::new();
        r.reset(frame.epoch);
        for (i, d) in parts.iter().enumerate() {
            if i == 10 || i == 90 {
                continue;
            }
            assert!(r.push_at(d, t0).unwrap().frames.is_empty());
        }

        let nacks = r.collect_nacks(t0 + Duration::from_millis(2), Duration::from_millis(2), 6);
        assert_eq!(nacks.len(), 2);
        assert_eq!(nacks[0].epoch, 4);
        assert_eq!(nacks[0].frame, 100);
        assert_eq!(nacks[0].base_index, 10);
        assert_eq!(nacks[0].frag_count, 120);
        assert_eq!(nacks[0].missing_indices().collect::<Vec<_>>(), vec![10]);

        assert_eq!(nacks[1].epoch, 4);
        assert_eq!(nacks[1].frame, 100);
        assert_eq!(nacks[1].base_index, 90);
        assert_eq!(nacks[1].frag_count, 120);
        assert_eq!(nacks[1].missing_indices().collect::<Vec<_>>(), vec![90]);
        assert_eq!(r.stats().nack_sent, 2);

        // Both NackDatagrams roundtrip cleanly and second call produces no duplicates.
        for dg in &nacks {
            assert_eq!(crate::media::NackDatagram::parse(&dg.write()), Some(*dg));
        }
        assert!(r.collect_nacks(t0 + Duration::from_millis(3), Duration::from_millis(2), 6).is_empty());

        // Delivering resent fragments 10 and 90 completes the 120-fragment frame bit-exact.
        assert!(r.push_at(&parts[10], t0 + Duration::from_millis(6)).unwrap().frames.is_empty());
        let done = r.push_at(&parts[90], t0 + Duration::from_millis(6)).unwrap();
        assert_eq!(done.frames, vec![frame]);
        assert_eq!(done.missed, None);
        assert_eq!(r.stats().nack_repaired, 2);
        assert_eq!(r.buffered_bytes, 0);
    }

    #[test]
    fn nack_handles_mid_frame_vs_tail_loss_and_reorder_grace_rescue() {
        let t0 = Instant::now();
        let f0 = Frame {
            key: true,
            recovery: false,
            epoch: 0,
            number: 0,
            capture_us: 1000,
            data: bytes(19 * 1176 + 300, 5),
        };
        let f1 = Frame {
            key: false,
            recovery: false,
            epoch: 0,
            number: 1,
            capture_us: 2000,
            data: bytes(500, 6),
        };
        let p0 = fragment(&f0.data, f0.key, f0.recovery, f0.epoch, f0.number, f0.capture_us, HEADER + 1176);
        let p1 = fragment(&f1.data, f1.key, f1.recovery, f1.epoch, f1.number, f1.capture_us, HEADER + 1176);
        assert_eq!(p0.len(), 20);

        let mut r = Reassembler::new();
        r.set_reorder_grace(Duration::from_millis(20));

        // Paced arrival: frag 0 at t0, frags 1..19 (dropping mid-frame 5 and tail 19) up to t0 + 2500us.
        assert!(r.push_at(&p0[0], t0).unwrap().frames.is_empty());
        for (i, d) in p0.iter().enumerate().take(19).skip(1) {
            if i == 5 {
                continue;
            }
            let ts = t0 + Duration::from_micros(100 * i as u64 + 700);
            assert!(r.push_at(d, ts).unwrap().frames.is_empty());
        }
        // Last fragment seen (index 18) arrived at t0 + 2500us.
        // Frame 1 completes at t0 + 2500us and waits in ready_queue.
        let hold = r.push_at(&p1[0], t0 + Duration::from_micros(2500)).unwrap();
        assert!(hold.frames.is_empty());

        // At t0 + 2500us (age_first = 2.5ms >= 2ms, age_last = 0ms < 2ms):
        // ONLY mid-frame gap [5] (< highest_seen 18) is NACKed; tail [19] waits for age_last.
        let n1 = r.collect_nacks(t0 + Duration::from_micros(2500), Duration::from_millis(2), 6);
        assert_eq!(n1.len(), 1);
        assert_eq!(n1[0].missing_indices().collect::<Vec<_>>(), vec![5]);

        // At t0 + 4500us (age_last = 2ms >= 2ms): tail fragment [19] is now NACKed; [5] is not repeated.
        let n2 = r.collect_nacks(t0 + Duration::from_micros(4500), Duration::from_millis(2), 6);
        assert_eq!(n2.len(), 1);
        assert_eq!(n2[0].missing_indices().collect::<Vec<_>>(), vec![19]);
        assert_eq!(r.stats().nack_sent, 2);

        // Both resent fragments arrive within the 20 ms grace window -> delivers [f0, f1] in order!
        assert!(r.push_at(&p0[5], t0 + Duration::from_millis(8)).unwrap().frames.is_empty());
        let rescued = r.push_at(&p0[19], t0 + Duration::from_millis(10)).unwrap();
        assert_eq!(rescued.frames, vec![f0, f1]);
        assert_eq!(rescued.missed, None);
        assert_eq!(r.take_lost(), None);
        assert_eq!(r.stats().nack_repaired, 2);
        assert_eq!(r.stats().reorder_saved, 1);
        assert_eq!(r.stats().reorder_evicted, 0);
        assert_eq!(r.buffered_bytes, 0);
    }
}
