//! RFC-2198-style single-step redundant audio packetization (RED).
//!
//! RemoteMan configures Opus with `OPUS_APPLICATION_RESTRICTED_LOWDELAY`, which forces CELT-only
//! mode (2.5 ms lookahead instead of 6.5 ms) where Opus SILK LBRR in-band FEC does not exist.
//! Carrying a redundant copy of the immediately preceding Opus packet (`seq - 1`) inside packet
//! `seq` recovers isolated single-packet WAN losses bit-exact with zero extra latency whenever
//! the receiver's jitter buffer holds at least 2 frames (20 ms).
//!
//! Wire format when [`FLAG_RED`] (`0x02`) is set in `media::Packet.flags`:
//!
//! ```text
//! [prev_len: u16 LE][prev_opus_packet: prev_len bytes][curr_opus_packet: remaining bytes]
//! ```

/// Flag bit in `media::Packet.flags` indicating that the audio payload is RED-packed
/// (`prev` + `curr`).
pub const FLAG_RED: u8 = 0x02;

/// Default maximum RED wire payload in bytes. Leaves headroom for the 16-byte media header and
/// QUIC/UDP/IP overhead within a 1200-byte MTU while fitting stereo and modest surround packets.
pub const DEFAULT_MAX_RED_PAYLOAD: usize = 1100;

/// Packs RFC-2198-style single-step redundant audio payloads (`prev` + `curr`).
#[derive(Debug, Clone)]
pub struct RedPacker {
    prev: Option<Vec<u8>>,
    prev_seq: Option<u32>,
    max_payload: usize,
}

impl Default for RedPacker {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RED_PAYLOAD)
    }
}

impl RedPacker {
    /// Create a packer that only emits RED payloads whose combined size is at most
    /// `max_payload` bytes.
    pub fn new(max_payload: usize) -> Self {
        Self { prev: None, prev_seq: None, max_payload }
    }

    /// Maximum combined RED wire payload size, in bytes.
    pub fn max_payload(&self) -> usize {
        self.max_payload
    }

    /// Update the maximum combined RED wire payload size, in bytes.
    pub fn set_max_payload(&mut self, max_payload: usize) {
        self.max_payload = max_payload;
    }

    /// Clear saved previous-packet state (call on silence break / `start == true`).
    pub fn reset(&mut self) {
        self.prev = None;
        self.prev_seq = None;
    }

    /// Pack the current Opus frame `curr` with sequence number `seq`.
    ///
    /// Returns `(wire_payload, is_red)`. The previous packet is attached only when:
    /// - `enabled` is `true`,
    /// - the saved packet is immediately preceding (`prev_seq == Some(seq.wrapping_sub(1))`),
    /// - both `prev` and `curr` are non-empty,
    /// - `prev.len()` fits in `u16`, and
    /// - `2 + prev.len() + curr.len() <= max_payload`.
    ///
    /// Otherwise `curr` is returned untouched with `is_red == false`. In all cases (when `curr`
    /// is non-empty), `curr` is saved as the candidate previous packet for `seq.wrapping_add(1)`.
    pub fn pack(&mut self, seq: u32, curr: &[u8], enabled: bool) -> (Vec<u8>, bool) {
        if curr.is_empty() {
            self.reset();
            return (Vec::new(), false);
        }

        let mut is_red = false;
        let out = if enabled
            && self.prev_seq == Some(seq.wrapping_sub(1))
            && let Some(prev) = self.prev.as_deref()
            && !prev.is_empty()
            && let Ok(prev_len) = u16::try_from(prev.len())
            && 2usize.saturating_add(prev.len()).saturating_add(curr.len()) <= self.max_payload
        {
            is_red = true;
            let mut wire = Vec::with_capacity(2 + prev.len() + curr.len());
            wire.extend_from_slice(&prev_len.to_le_bytes());
            wire.extend_from_slice(prev);
            wire.extend_from_slice(curr);
            wire
        } else {
            curr.to_vec()
        };

        if let Some(buf) = &mut self.prev {
            buf.clear();
            buf.extend_from_slice(curr);
        } else {
            self.prev = Some(curr.to_vec());
        }
        self.prev_seq = Some(seq);

        (out, is_red)
    }
}

/// Unpack a possibly RED-packed audio payload into `(prev, curr)` slices with zero copying.
///
/// When `is_red` is `false`, returns `Some((None, payload))`.
/// When `is_red` is `true`, strictly validates bounds and returns `None` if `payload.len() < 2`
/// or `2 + prev_len > payload.len()`. Never panics on truncated or corrupted input.
pub fn unpack_red(payload: &[u8], is_red: bool) -> Option<(Option<&[u8]>, &[u8])> {
    if !is_red {
        return Some((None, payload));
    }
    if payload.len() < 2 {
        return None;
    }
    let prev_len = u16::from_le_bytes([payload[0], payload[1]]) as usize;
    let split = 2usize.checked_add(prev_len)?;
    if split > payload.len() {
        return None;
    }
    let prev = (prev_len > 0).then_some(&payload[2..split]);
    let curr = &payload[split..];
    Some((prev, curr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Encoder;
    use crate::testing::sine;
    use crate::{Channels, FRAME_SAMPLES};

    #[test]
    fn pack_and_unpack_stereo_sequence() {
        let mut encoder = Encoder::new(Channels::Stereo).unwrap();
        let pcm = sine(440.0, 0.5, 5 * FRAME_SAMPLES, 2);
        let frames: Vec<Vec<u8>> = pcm.chunks(FRAME_SAMPLES * 2).map(|f| encoder.encode(f).unwrap()).collect();

        let mut packer = RedPacker::default();
        // First packet has no predecessor.
        let (wire0, red0) = packer.pack(10, &frames[0], true);
        assert!(!red0);
        assert_eq!(wire0, frames[0]);
        assert_eq!(unpack_red(&wire0, red0), Some((None, frames[0].as_slice())));

        // Subsequent consecutive packets carry RED.
        for i in 1..frames.len() {
            let (wire, is_red) = packer.pack(10 + i as u32, &frames[i], true);
            assert!(is_red, "stereo frame {i} should carry RED");
            assert_eq!(wire.len(), 2 + frames[i - 1].len() + frames[i].len());
            let (prev, curr) = unpack_red(&wire, is_red).unwrap();
            assert_eq!(prev, Some(frames[i - 1].as_slice()));
            assert_eq!(curr, frames[i].as_slice());
        }
    }

    #[test]
    fn pack_and_unpack_surround_respects_mtu_cap() {
        let mut encoder = Encoder::new(Channels::Surround71).unwrap();
        // Busy noise generates larger surround packets (~560 bytes each at 448 kbit/s).
        let mut seed = 0x1234_5678u32;
        let noise: Vec<f32> = (0..20 * FRAME_SAMPLES * 8)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        let packets: Vec<Vec<u8>> = noise.chunks(FRAME_SAMPLES * 8).map(|f| encoder.encode(f).unwrap()).collect();

        let mut packer = RedPacker::new(DEFAULT_MAX_RED_PAYLOAD);
        let mut red_count = 0usize;
        let mut skipped_for_mtu = 0usize;
        for (i, pkt) in packets.iter().enumerate() {
            let (wire, is_red) = packer.pack(i as u32, pkt, true);
            if is_red {
                assert!(wire.len() <= DEFAULT_MAX_RED_PAYLOAD);
                let (prev, curr) = unpack_red(&wire, true).unwrap();
                assert_eq!(prev, Some(packets[i - 1].as_slice()));
                assert_eq!(curr, pkt.as_slice());
                red_count += 1;
            } else {
                assert_eq!(wire, *pkt);
                if i > 0 && 2 + packets[i - 1].len() + pkt.len() > DEFAULT_MAX_RED_PAYLOAD {
                    skipped_for_mtu += 1;
                }
            }
        }
        // At 448 kbit/s noise (~560 B/pkt), combined > 1100 B so MTU cap must skip oversized RED.
        assert!(skipped_for_mtu > 0, "expected large 7.1 noise packets to hit MTU cap");

        // Now verify exact MTU boundary behavior with synthetic surround-sized payloads.
        let mut exact = RedPacker::new(1100);
        let a = vec![0xAA; 549];
        let b = vec![0xBB; 549]; // 2 + 549 + 549 == 1100 -> fits!
        let c = vec![0xCC; 550]; // 2 + 549 + 550 == 1101 -> exceeds!
        let d = vec![0xDD; 300]; // 2 + 550 + 300 == 852 -> fits again!
        assert!(!exact.pack(0, &a, true).1);
        let (wb, rb) = exact.pack(1, &b, true);
        assert!(rb && wb.len() == 1100);
        assert_eq!(unpack_red(&wb, rb), Some((Some(a.as_slice()), b.as_slice())));
        let (wc, rc) = exact.pack(2, &c, true);
        assert!(!rc && wc == c);
        let (wd, rd) = exact.pack(3, &d, true);
        assert!(rd && wd.len() == 852);
        assert_eq!(unpack_red(&wd, rd), Some((Some(c.as_slice()), d.as_slice())));
        let _ = red_count;
    }

    #[test]
    fn sequence_wrap_gap_disabled_and_reset() {
        let mut packer = RedPacker::default();
        let p0 = b"pkt0";
        let p1 = b"pkt1";
        let p2 = b"pkt2";

        // Sequence wrapping from u32::MAX to 0 works seamlessly.
        assert!(!packer.pack(u32::MAX, p0, true).1);
        let (w1, r1) = packer.pack(0, p1, true);
        assert!(r1);
        assert_eq!(unpack_red(&w1, true), Some((Some(&p0[..]), &p1[..])));

        // Non-consecutive sequence number omits RED.
        let (w_gap, r_gap) = packer.pack(5, p2, true);
        assert!(!r_gap);
        assert_eq!(w_gap, p2);

        // Disabled omits RED, but remembers previous packet for immediate re-enable.
        let (w_off, r_off) = packer.pack(6, p0, false);
        assert!(!r_off);
        assert_eq!(w_off, p0);
        let (w_on, r_on) = packer.pack(7, p1, true);
        assert!(r_on);
        assert_eq!(unpack_red(&w_on, true), Some((Some(&p0[..]), &p1[..])));

        // Reset on silence break prevents attaching stale pre-silence packet.
        packer.reset();
        let (w_after, r_after) = packer.pack(8, p2, true);
        assert!(!r_after);
        assert_eq!(w_after, p2);
    }

    #[test]
    fn unpack_rejects_malformed_and_truncated_inputs() {
        // Non-RED always succeeds without touching payload.
        assert_eq!(unpack_red(&[], false), Some((None, &[][..])));
        assert_eq!(unpack_red(&[1], false), Some((None, &[1][..])));

        // Truncated header (< 2 bytes).
        assert_eq!(unpack_red(&[], true), None);
        assert_eq!(unpack_red(&[0x01], true), None);

        // prev_len exceeds remaining payload.
        assert_eq!(unpack_red(&[1, 0], true), None);
        assert_eq!(unpack_red(&[5, 0, 1, 2, 3, 4], true), None);
        assert_eq!(unpack_red(&[0xFF, 0xFF, 1, 2, 3], true), None);

        // Zero prev_len yields prev = None and remaining curr.
        assert_eq!(unpack_red(&[0, 0, 9, 8], true), Some((None, &[9, 8][..])));
        assert_eq!(unpack_red(&[0, 0], true), Some((None, &[][..])));

        // Exact boundary where curr is empty (2 + prev_len == payload.len()).
        assert_eq!(unpack_red(&[2, 0, 7, 8], true), Some((Some(&[7, 8][..]), &[][..])));

        // Deterministic fuzz over arbitrary random slices: must never panic.
        let mut seed = 0xDEAD_BEEFu64;
        for len in 0..=64 {
            for _ in 0..32 {
                let mut buf = vec![0u8; len];
                for b in &mut buf {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    *b = (seed >> 56) as u8;
                }
                if let Some((prev, curr)) = unpack_red(&buf, true) {
                    let prev_len = prev.map_or(0, |p| p.len());
                    assert_eq!(2 + prev_len + curr.len(), buf.len());
                }
            }
        }
    }
}
