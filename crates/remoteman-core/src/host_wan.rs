//! Shared host-side WAN fragment cache for selective sub-RTT NACK retransmission.
//!
//! When interleaved FEC cannot repair a large WAN burst loss, a single keyframe request stalls
//! video for a full RTT plus encoder/IDR spike. [`HostFragmentRing`] retains the last few
//! primary frames' `KIND_VIDEO` data datagrams for up to [`MAX_AGE`] (45 ms) under a strict
//! memory ceiling ([`MAX_CACHED_BYTES`] = 512 KiB) and answers selective fragment NACKs with
//! per-fragment single-resend anti-amplification protection.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use remoteman_proto::video::{Fragment, HEADER, KIND_VIDEO};

/// Maximum number of recent primary frames retained in [`HostFragmentRing`].
pub const MAX_CACHED_FRAMES: usize = 4;
/// Hard ceiling on total cached fragment bytes across all frames (512 KiB).
pub const MAX_CACHED_BYTES: usize = 512 * 1024;
/// Maximum age of a cached frame before automatic expiration (45 ms).
pub const MAX_AGE: Duration = Duration::from_millis(45);
/// Maximum fragments resent in a single [`HostFragmentRing::answer_nack`] call.
pub const MAX_NACK_RESEND: usize = 8;

/// Snapshot of [`HostFragmentRing`] occupancy and cumulative NACK counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FragmentRingStats {
    pub cached_frames: usize,
    pub cached_bytes: usize,
    pub nacks_served: u64,
    pub fragments_resent: u64,
}

struct CachedFrame {
    epoch: u16,
    frame: u32,
    stored_at: Instant,
    bytes: usize,
    fragments: Vec<Vec<u8>>,
    /// One bit per fragment index (`0..fragments.len()`); set once resent so no fragment can
    /// ever be retransmitted more than once.
    resent: Vec<u64>,
}

/// Bounded, TTL-expiring cache of recent primary `KIND_VIDEO` datagrams for selective NACK
/// retransmission over WAN.
#[derive(Default)]
pub struct HostFragmentRing {
    entries: VecDeque<CachedFrame>,
    cached_bytes: usize,
    nacks_served: u64,
    fragments_resent: u64,
}

impl HostFragmentRing {
    /// Create an empty fragment ring.
    pub fn new() -> Self {
        Self::default()
    }

    /// Store one primary frame's `KIND_VIDEO` data datagrams keyed by `(epoch, frame)`.
    ///
    /// Non-`KIND_VIDEO` packets (such as parity or frame-timing datagrams) are ignored. Frames
    /// exceeding [`MAX_CACHED_BYTES`] on their own are skipped to preserve the hard memory cap;
    /// otherwise oldest entries are evicted until both [`MAX_CACHED_FRAMES`] and
    /// [`MAX_CACHED_BYTES`] are satisfied.
    pub fn store_frame(
        &mut self,
        epoch: u16,
        frame: u32,
        fragments: Vec<Vec<u8>>,
        now: Instant,
    ) {
        self.evict_expired(now);

        let mut data: Vec<Vec<u8>> = fragments
            .into_iter()
            .filter(|d| d.first() == Some(&KIND_VIDEO))
            .collect();
        if data.is_empty() {
            return;
        }

        // If datagrams carry full `Fragment` headers matching `0..len` and arrived out of order,
        // normalize them into ascending fragment-index order.
        if data.iter().all(|d| d.len() >= HEADER) {
            let mut parsed_ok = true;
            let mut in_order = true;
            for (pos, d) in data.iter().enumerate() {
                match Fragment::parse(d) {
                    Ok((hdr, _)) if (hdr.index as usize) < data.len() => {
                        if hdr.index as usize != pos {
                            in_order = false;
                        }
                    }
                    _ => {
                        parsed_ok = false;
                        break;
                    }
                }
            }
            if parsed_ok && !in_order {
                data.sort_by_key(|d| Fragment::parse(d).map_or(u16::MAX, |(h, _)| h.index));
            }
        }

        let frame_bytes: usize = data.iter().map(Vec::len).sum();
        if frame_bytes > MAX_CACHED_BYTES {
            return;
        }

        // Replace any stale entry with the same `(epoch, frame)` key.
        if let Some(pos) = self.entries.iter().position(|e| e.epoch == epoch && e.frame == frame)
            && let Some(removed) = self.entries.remove(pos)
        {
            self.cached_bytes = self.cached_bytes.saturating_sub(removed.bytes);
        }

        while self.entries.len() >= MAX_CACHED_FRAMES
            || self.cached_bytes.saturating_add(frame_bytes) > MAX_CACHED_BYTES
        {
            let Some(oldest) = self.entries.pop_front() else {
                break;
            };
            self.cached_bytes = self.cached_bytes.saturating_sub(oldest.bytes);
        }

        let bitset_words = data.len().div_ceil(64);
        self.entries.push_back(CachedFrame {
            epoch,
            frame,
            stored_at: now,
            bytes: frame_bytes,
            fragments: data,
            resent: vec![0u64; bitset_words],
        });
        self.cached_bytes += frame_bytes;
    }

    /// Answer a selective NACK for `(epoch, frame)` covering fragment indices
    /// `base_index + bit` for each set bit in `missing_mask`.
    ///
    /// - Returns empty when the frame is expired, evicted, or belongs to a different epoch.
    /// - Marks every returned fragment in a per-fragment bitset so each fragment is resent at
    ///   most ONCE (preventing NACK reflection/amplification).
    /// - Caps each call at [`MAX_NACK_RESEND`] (8) fragments so urgent resend bursts stay small.
    pub fn answer_nack(
        &mut self,
        epoch: u16,
        frame: u32,
        base_index: u16,
        missing_mask: u64,
        now: Instant,
    ) -> Vec<Vec<u8>> {
        self.evict_expired(now);
        if missing_mask == 0 {
            return Vec::new();
        }

        let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.epoch == epoch && e.frame == frame)
        else {
            return Vec::new();
        };

        let frag_len = entry.fragments.len();
        let mut out = Vec::with_capacity(
            (missing_mask.count_ones() as usize).min(MAX_NACK_RESEND),
        );
        let mut mask = missing_mask;
        while mask != 0 && out.len() < MAX_NACK_RESEND {
            let bit = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let Some(idx) = (base_index as usize).checked_add(bit) else {
                continue;
            };
            if idx >= frag_len {
                break;
            }
            let word = idx / 64;
            let flag = 1u64 << (idx % 64);
            if entry.resent[word] & flag != 0 {
                continue;
            }
            entry.resent[word] |= flag;
            out.push(entry.fragments[idx].clone());
        }

        if !out.is_empty() {
            self.nacks_served += 1;
            self.fragments_resent += out.len() as u64;
        }
        out
    }

    /// Drop all cached frames (for stream restart or epoch change).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.cached_bytes = 0;
    }

    /// Evict entries older than [`MAX_AGE`] relative to `now`.
    pub fn expire(&mut self, now: Instant) {
        self.evict_expired(now);
    }

    /// Current occupancy and cumulative NACK resend counters.
    pub fn stats(&self) -> FragmentRingStats {
        FragmentRingStats {
            cached_frames: self.entries.len(),
            cached_bytes: self.cached_bytes,
            nacks_served: self.nacks_served,
            fragments_resent: self.fragments_resent,
        }
    }

    fn evict_expired(&mut self, now: Instant) {
        while let Some(front) = self.entries.front() {
            if now.saturating_duration_since(front.stored_at) > MAX_AGE {
                if let Some(removed) = self.entries.pop_front() {
                    self.cached_bytes = self.cached_bytes.saturating_sub(removed.bytes);
                }
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoteman_proto::video::{
        Frame, KIND_PARITY, KIND_PARITY_INTERLEAVED, fragment, fragment_with_interleaved_parity,
        fragment_with_parity,
    };

    fn make_frame_datagrams(epoch: u16, frame_no: u32, payload_bytes: usize, mtu: usize) -> Vec<Vec<u8>> {
        let payload: Vec<u8> = (0..payload_bytes).map(|i| (i.wrapping_mul(31) ^ frame_no as usize) as u8).collect();
        fragment(&payload, frame_no == 0, false, epoch, frame_no, 1_000, mtu)
    }

    #[test]
    fn selective_nack_at_base_0_and_base_64_filters_parity() {
        let t0 = Instant::now();
        let mut ring = HostFragmentRing::new();

        // Build a 72-fragment frame with interleaved parity mixed in.
        let payload = vec![0xABu8; 72 * 1_000];
        let f = Frame { key: true, recovery: false, epoch: 3, number: 42, capture_us: 99_000, data: payload };
        let with_interleaved = fragment_with_interleaved_parity(1_024, &f, 4, 10);
        let data_count = with_interleaved.iter().filter(|d| d[0] == KIND_VIDEO).count();
        let parity_count = with_interleaved.iter().filter(|d| d[0] == KIND_PARITY_INTERLEAVED).count();
        assert!(data_count >= 70);
        assert!(parity_count > 0);

        let expected_data: Vec<Vec<u8>> = with_interleaved
            .iter()
            .filter(|d| d[0] == KIND_VIDEO)
            .cloned()
            .collect();
        let expected_bytes: usize = expected_data.iter().map(Vec::len).sum();

        ring.store_frame(3, 42, with_interleaved, t0);
        assert_eq!(ring.stats().cached_frames, 1);
        assert_eq!(ring.stats().cached_bytes, expected_bytes);

        // Selective NACK at base_index = 0 for indices 0, 3, 63.
        let mask0 = (1u64 << 0) | (1u64 << 3) | (1u64 << 63);
        let resent0 = ring.answer_nack(3, 42, 0, mask0, t0 + Duration::from_millis(5));
        assert_eq!(resent0.len(), 3);
        assert_eq!(resent0[0], expected_data[0]);
        assert_eq!(resent0[1], expected_data[3]);
        assert_eq!(resent0[2], expected_data[63]);
        assert!(resent0.iter().all(|d| d[0] == KIND_VIDEO));

        // Selective NACK at base_index = 64 for indices 64, 66, 69.
        let mask64 = (1u64 << 0) | (1u64 << 2) | (1u64 << 5);
        let resent64 = ring.answer_nack(3, 42, 64, mask64, t0 + Duration::from_millis(6));
        assert_eq!(resent64.len(), 3);
        assert_eq!(resent64[0], expected_data[64]);
        assert_eq!(resent64[1], expected_data[66]);
        assert_eq!(resent64[2], expected_data[69]);

        let stats = ring.stats();
        assert_eq!(stats.nacks_served, 2);
        assert_eq!(stats.fragments_resent, 6);

        // Legacy KIND_PARITY packets are also excluded on store.
        let legacy = fragment_with_parity(&[7u8; 5_000], false, false, 3, 43, 100_000, 1_024, 2);
        assert!(legacy.iter().any(|d| d[0] == KIND_PARITY));
        let legacy_data_bytes: usize = legacy.iter().filter(|d| d[0] == KIND_VIDEO).map(Vec::len).sum();
        ring.store_frame(3, 43, legacy, t0 + Duration::from_millis(10));
        assert_eq!(ring.stats().cached_frames, 2);
        assert_eq!(ring.stats().cached_bytes, expected_bytes + legacy_data_bytes);
    }

    #[test]
    fn single_resend_anti_amplification_and_max_8_cap() {
        let t0 = Instant::now();
        let mut ring = HostFragmentRing::new();
        let frags = make_frame_datagrams(1, 10, 20 * 1_000, 1_024);
        assert!(frags.len() >= 15);
        ring.store_frame(1, 10, frags.clone(), t0);

        // Ask for 12 missing fragments at once -> capped at MAX_NACK_RESEND (8): indices 0..8.
        let mask12 = (1u64 << 12) - 1;
        let first = ring.answer_nack(1, 10, 0, mask12, t0 + Duration::from_millis(2));
        assert_eq!(first.len(), MAX_NACK_RESEND);
        for (i, pkt) in first.iter().enumerate() {
            assert_eq!(pkt, &frags[i]);
        }

        // Repeating the exact same NACK NEVER resends 0..8; only the remaining 4 (8..12) go out.
        let second = ring.answer_nack(1, 10, 0, mask12, t0 + Duration::from_millis(3));
        assert_eq!(second.len(), 4);
        for (offset, pkt) in second.iter().enumerate() {
            assert_eq!(pkt, &frags[8 + offset]);
        }

        // Any third repeat (even spanning single or shifted base_index) returns empty.
        assert!(ring.answer_nack(1, 10, 0, mask12, t0 + Duration::from_millis(4)).is_empty());
        assert!(ring.answer_nack(1, 10, 4, 0xFF, t0 + Duration::from_millis(5)).is_empty());

        let stats = ring.stats();
        assert_eq!(stats.nacks_served, 2);
        assert_eq!(stats.fragments_resent, 12);
    }

    #[test]
    fn ttl_45ms_expiry() {
        let t0 = Instant::now();
        let mut ring = HostFragmentRing::new();
        let frags = make_frame_datagrams(2, 1, 4_000, 1_024);
        ring.store_frame(2, 1, frags.clone(), t0);

        // Still valid at exact 45 ms boundary.
        let ok = ring.answer_nack(2, 1, 0, 1, t0 + MAX_AGE);
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0], frags[0]);
        assert_eq!(ring.stats().cached_frames, 1);

        // Expired at 45 ms + 1 us.
        let expired = ring.answer_nack(2, 1, 0, 1 << 1, t0 + MAX_AGE + Duration::from_micros(1));
        assert!(expired.is_empty());
        assert_eq!(ring.stats().cached_frames, 0);
        assert_eq!(ring.stats().cached_bytes, 0);
    }

    #[test]
    fn memory_cap_512kb_and_max_4_frame_eviction() {
        let t0 = Instant::now();
        let mut ring = HostFragmentRing::new();

        // 1. MAX_CACHED_FRAMES = 4 evicts oldest frame when storing a 5th small frame.
        for f in 1..=5u32 {
            let frags = make_frame_datagrams(1, f, 2_000, 1_024);
            ring.store_frame(1, f, frags, t0 + Duration::from_millis(f as u64));
        }
        assert_eq!(ring.stats().cached_frames, MAX_CACHED_FRAMES);
        assert!(ring.answer_nack(1, 1, 0, 1, t0 + Duration::from_millis(6)).is_empty());
        assert_eq!(ring.answer_nack(1, 2, 0, 1, t0 + Duration::from_millis(6)).len(), 1);
        assert_eq!(ring.answer_nack(1, 5, 0, 1, t0 + Duration::from_millis(6)).len(), 1);

        // 2. Hard 512 KiB memory cap evicts oldest frames even when fewer than 4 frames are held.
        ring.clear();
        assert_eq!(ring.stats().cached_frames, 0);
        assert_eq!(ring.stats().cached_bytes, 0);

        // Each frame ~220 KiB: frame 1 fits (220 KiB), frame 2 fits (440 KiB), frame 3 evicts
        // frame 1 so total stays <= 512 KiB (~440 KiB across frames 2 & 3).
        let big = |no: u32| make_frame_datagrams(7, no, 220 * 1_024, 1_200);
        ring.store_frame(7, 1, big(1), t0);
        ring.store_frame(7, 2, big(2), t0 + Duration::from_millis(1));
        assert_eq!(ring.stats().cached_frames, 2);
        assert!(ring.stats().cached_bytes <= MAX_CACHED_BYTES);

        ring.store_frame(7, 3, big(3), t0 + Duration::from_millis(2));
        assert_eq!(ring.stats().cached_frames, 2);
        assert!(ring.stats().cached_bytes <= MAX_CACHED_BYTES);
        assert!(ring.answer_nack(7, 1, 0, 1, t0 + Duration::from_millis(3)).is_empty());
        assert_eq!(ring.answer_nack(7, 2, 0, 1, t0 + Duration::from_millis(3)).len(), 1);
        assert_eq!(ring.answer_nack(7, 3, 0, 1, t0 + Duration::from_millis(3)).len(), 1);

        // A single frame larger than 512 KiB is skipped without corrupting or evicting valid cache.
        let bytes_before = ring.stats().cached_bytes;
        let frames_before = ring.stats().cached_frames;
        let huge = make_frame_datagrams(7, 4, 600 * 1_024, 1_200);
        ring.store_frame(7, 4, huge, t0 + Duration::from_millis(4));
        assert_eq!(ring.stats().cached_frames, frames_before);
        assert_eq!(ring.stats().cached_bytes, bytes_before);
        assert!(ring.answer_nack(7, 4, 0, 1, t0 + Duration::from_millis(5)).is_empty());
    }

    #[test]
    fn epoch_mismatch_and_clear_safety() {
        let t0 = Instant::now();
        let mut ring = HostFragmentRing::new();
        let frags_e1 = make_frame_datagrams(1, 5, 3_000, 1_024);
        ring.store_frame(1, 5, frags_e1.clone(), t0);

        // Wrong epoch never matches frame 5 and never consumes its resent bits.
        assert!(ring.answer_nack(2, 5, 0, 1, t0 + Duration::from_millis(1)).is_empty());
        assert!(ring.answer_nack(0, 5, 0, 1, t0 + Duration::from_millis(1)).is_empty());

        // Matching epoch still works cleanly.
        let res = ring.answer_nack(1, 5, 0, 1, t0 + Duration::from_millis(2));
        assert_eq!(res, vec![frags_e1[0].clone()]);

        // Out-of-bounds base_index near u16::MAX never wraps around to low indices.
        assert!(ring.answer_nack(1, 5, u16::MAX, u64::MAX, t0 + Duration::from_millis(3)).is_empty());

        // Clear wipes cached frames while preserving cumulative stats.
        ring.clear();
        assert_eq!(ring.stats().cached_frames, 0);
        assert_eq!(ring.stats().cached_bytes, 0);
        assert_eq!(ring.stats().nacks_served, 1);
        assert_eq!(ring.stats().fragments_resent, 1);
        assert!(ring.answer_nack(1, 5, 0, 1 << 1, t0 + Duration::from_millis(4)).is_empty());
    }
}
