//! Synthetic peer address table, lock-free active-direct-peer fast cache, and direct UDP
//! promotion/fallback tracking.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};
use std::time::{Duration, Instant};

const SYNTHETIC_PREFIX_0: u16 = 0xfd00;
const SYNTHETIC_PREFIX_1: u16 = 0x726d;
const SYNTHETIC_PORT: u16 = 7791;

const ADDR_KIND_NONE: u32 = 0;
const ADDR_KIND_V4: u32 = 4;
const ADDR_KIND_V6: u32 = 6;

const LAST_SEEN_MS_BITS: u32 = 44;
const LAST_SEEN_MS_MASK: u64 = (1u64 << LAST_SEEN_MS_BITS) - 1;
const EPOCH_MASK: u64 = (1u64 << (64 - LAST_SEEN_MS_BITS)) - 1;

#[derive(Debug)]
pub struct PeerRecord {
    pub fp: [u8; 32],
    pub slot: u32,
    pub synthetic: SocketAddr,
    /// Direct peer socket address when hole-punching succeeds, bypassing the relay.
    pub direct_addr: Option<SocketAddr>,
    /// Monotonic milliseconds since `PeerTable::epoch` + 1 (`0` means unset).
    /// Stored atomically so inbound direct packets update liveness under a shared read lock.
    direct_last_seen_ms: AtomicU64,
    pub candidates: Vec<SocketAddr>,
}

/// Resolution result for an outgoing QUIC packet targeting a synthetic peer address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutgoingRoute {
    Direct(SocketAddr),
    Relay([u8; 32]),
}

#[derive(Debug)]
pub struct PeerTable {
    epoch: Instant,
    next_slot: u32,
    by_fp: HashMap<[u8; 32], PeerRecord>,
    by_addr: HashMap<SocketAddr, [u8; 32]>,
    by_direct: HashMap<SocketAddr, [u8; 32]>,
}

impl Default for PeerTable {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerTable {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            next_slot: 0,
            by_fp: HashMap::new(),
            by_addr: HashMap::new(),
            by_direct: HashMap::new(),
        }
    }

    #[inline]
    fn instant_to_ms(&self, now: Instant) -> u64 {
        let ms = now.saturating_duration_since(self.epoch).as_millis();
        u64::try_from(ms)
            .unwrap_or(LAST_SEEN_MS_MASK - 1)
            .min(LAST_SEEN_MS_MASK - 1)
            .saturating_add(1)
    }

    #[inline]
    fn ms_to_instant(&self, raw: u64) -> Option<Instant> {
        raw.checked_sub(1)
            .map(|ms| self.epoch + Duration::from_millis(ms))
    }

    /// Registers `fp` and returns `(synthetic_addr, is_new_peer)`.
    pub fn register(&mut self, fp: [u8; 32]) -> (SocketAddr, bool) {
        if let Some(existing) = self.by_fp.get(&fp) {
            return (existing.synthetic, false);
        }
        self.next_slot = self.next_slot.wrapping_add(1).max(1);
        let slot = self.next_slot;
        let synthetic = slot_to_synthetic(slot);
        self.by_addr.insert(synthetic, fp);
        self.by_fp.insert(
            fp,
            PeerRecord {
                fp,
                slot,
                synthetic,
                direct_addr: None,
                direct_last_seen_ms: AtomicU64::new(0),
                candidates: Vec::new(),
            },
        );
        (synthetic, true)
    }

    pub fn lookup_by_addr(&self, addr: &SocketAddr) -> Option<&PeerRecord> {
        let fp = self.by_addr.get(addr)?;
        self.by_fp.get(fp)
    }

    pub fn lookup_by_fp(&self, fp: &[u8; 32]) -> Option<&PeerRecord> {
        self.by_fp.get(fp)
    }

    pub fn record_candidate(&mut self, fp: &[u8; 32], cand: SocketAddr) {
        let cand = normalize_addr(cand);
        if let Some(rec) = self.by_fp.get_mut(fp) {
            if !rec.candidates.contains(&cand) && rec.candidates.len() < 8 {
                rec.candidates.push(cand);
            }
            self.by_direct.entry(cand).or_insert(*fp);
        }
    }

    pub fn set_direct_addr(&mut self, fp: &[u8; 32], direct: Option<SocketAddr>, now: Instant) {
        let now_ms = self.instant_to_ms(now);
        let Some(rec) = self.by_fp.get_mut(fp) else {
            return;
        };
        if let Some(prev) = rec.direct_addr.take() {
            let norm = normalize_addr(prev);
            if !rec.candidates.contains(&norm) {
                self.by_direct.remove(&norm);
            }
        }
        if let Some(addr) = direct {
            let norm = normalize_addr(addr);
            rec.direct_addr = Some(norm);
            rec.direct_last_seen_ms.store(now_ms, Ordering::Relaxed);
            if !rec.candidates.contains(&norm) && rec.candidates.len() < 8 {
                rec.candidates.push(norm);
            }
            self.by_direct.insert(norm, *fp);
        } else {
            rec.direct_last_seen_ms.store(0, Ordering::Relaxed);
        }
    }

    fn merge_last_seen_by_slot(&self, slot: u32, raw_ms: u64) {
        if raw_ms == 0 {
            return;
        }
        let synthetic = slot_to_synthetic(slot);
        if let Some(rec) = self.lookup_by_addr(&synthetic)
            && rec.direct_addr.is_some()
        {
            rec.direct_last_seen_ms.fetch_max(raw_ms, Ordering::Relaxed);
        }
    }

    /// Maps an inbound direct-UDP packet back to the peer's synthetic address so QUIC sees
    /// a stable remote address across relay -> direct upgrades.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn lookup_inbound_direct(&self, from: SocketAddr) -> Option<(SocketAddr, [u8; 32])> {
        let norm = normalize_addr(from);
        let fp = self.by_direct.get(&norm)?;
        let rec = self.by_fp.get(fp)?;
        Some((rec.synthetic, *fp))
    }

    fn lookup_inbound_direct_and_touch(
        &self,
        from_norm: SocketAddr,
        now_ms: u64,
    ) -> Option<SocketAddr> {
        let fp = self.by_direct.get(&from_norm)?;
        let rec = self.by_fp.get(fp)?;
        rec.direct_last_seen_ms.fetch_max(now_ms, Ordering::Relaxed);
        Some(rec.synthetic)
    }

    fn any_direct_entry(&self) -> Option<(u32, SocketAddr, u64)> {
        self.by_fp.values().find_map(|r| {
            r.direct_addr
                .map(|addr| (r.slot, addr, r.direct_last_seen_ms.load(Ordering::Relaxed)))
        })
    }

    pub fn direct_peers_with_cache(
        &self,
        cached: Option<(u32, u64)>,
    ) -> Vec<([u8; 32], SocketAddr, Option<Instant>)> {
        self.by_fp
            .values()
            .filter_map(|r| {
                let d = r.direct_addr?;
                let mut raw = r.direct_last_seen_ms.load(Ordering::Relaxed);
                if let Some((slot, fast_ms)) = cached
                    && slot == r.slot
                {
                    raw = raw.max(fast_ms);
                }
                Some((r.fp, d, self.ms_to_instant(raw)))
            })
            .collect()
    }
}

/// Wait-free, zero-`unsafe` atomic seqlock cache for the active `DirectUdp` peer.
///
/// Steady-state `try_send` and `poll_recv` for an active `DirectUdp` gaming stream resolve
/// synthetic <-> direct addresses purely via atomic loads, never touching the `RwLock`.
/// Writers are serialized under `SharedPeerTable`'s write lock; concurrent readers observing a
/// version mismatch fall back cleanly to `SharedPeerTable`'s shared `RwLock::read()`.
#[derive(Debug, Default)]
struct FastDirectCache {
    seq: AtomicU64,
    synthetic_slot: AtomicU32,
    addr_kind: AtomicU32,
    addr_port_scope: AtomicU64,
    addr_hi: AtomicU64,
    addr_lo: AtomicU64,
    /// Upper 20 bits: `(seq >> 1) & EPOCH_MASK`; lower 44 bits: monotonic `last_seen_ms`.
    /// Packing epoch and timestamp in one atomic eliminates the TOCTOU window when a slot is
    /// demoted and backfilled concurrently with `touch_if_version`.
    last_seen_packed: AtomicU64,
}

impl FastDirectCache {
    #[inline]
    fn seq_epoch(seq: u64) -> u64 {
        (seq >> 1) & EPOCH_MASK
    }

    #[inline]
    fn pack_last_seen(epoch: u64, ms: u64) -> u64 {
        ((epoch & EPOCH_MASK) << LAST_SEEN_MS_BITS) | ms.min(LAST_SEEN_MS_MASK)
    }

    #[inline]
    fn unpack_epoch(packed: u64) -> u64 {
        packed >> LAST_SEEN_MS_BITS
    }

    #[inline]
    fn unpack_ms(packed: u64) -> u64 {
        packed & LAST_SEEN_MS_MASK
    }

    #[inline]
    fn encode_addr(addr: SocketAddr) -> Option<(u32, u64, u64, u64)> {
        match addr {
            SocketAddr::V4(v4) => Some((
                ADDR_KIND_V4,
                u64::from(v4.port()),
                u64::from(u32::from(*v4.ip())),
                0,
            )),
            SocketAddr::V6(v6) => {
                if v6.flowinfo() != 0 {
                    return None;
                }
                let octets = v6.ip().octets();
                let hi = u64::from_be_bytes(octets[0..8].try_into().unwrap());
                let lo = u64::from_be_bytes(octets[8..16].try_into().unwrap());
                let port_scope = u64::from(v6.port()) | (u64::from(v6.scope_id()) << 16);
                Some((ADDR_KIND_V6, port_scope, hi, lo))
            }
        }
    }

    #[inline]
    fn decode_addr(kind: u32, port_scope: u64, hi: u64, lo: u64) -> Option<SocketAddr> {
        let port = (port_scope & 0xffff) as u16;
        match kind {
            ADDR_KIND_V4 => Some(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(hi as u32),
                port,
            ))),
            ADDR_KIND_V6 => {
                let mut octets = [0u8; 16];
                octets[0..8].copy_from_slice(&hi.to_be_bytes());
                octets[8..16].copy_from_slice(&lo.to_be_bytes());
                let scope_id = (port_scope >> 16) as u32;
                Some(SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(octets),
                    port,
                    0,
                    scope_id,
                )))
            }
            _ => None,
        }
    }

    /// Must only be called while holding `SharedPeerTable::inner` write lock.
    fn set(&self, slot: u32, direct: SocketAddr, last_seen_ms: u64) {
        let Some((kind, port_scope, hi, lo)) = Self::encode_addr(direct) else {
            self.clear();
            return;
        };
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.synthetic_slot.store(slot, Ordering::Relaxed);
        self.addr_kind.store(kind, Ordering::Relaxed);
        self.addr_port_scope.store(port_scope, Ordering::Relaxed);
        self.addr_hi.store(hi, Ordering::Relaxed);
        self.addr_lo.store(lo, Ordering::Relaxed);
        let next = s.wrapping_add(2);
        let next_seq = if next == 0 { 2 } else { next };
        self.last_seen_packed.store(
            Self::pack_last_seen(Self::seq_epoch(next_seq), last_seen_ms),
            Ordering::Relaxed,
        );
        self.seq.store(next_seq, Ordering::Release);
    }

    /// Must only be called while holding `SharedPeerTable::inner` write lock.
    fn clear(&self) {
        let s = self.seq.load(Ordering::Relaxed);
        if s == 0 {
            return;
        }
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.synthetic_slot.store(0, Ordering::Relaxed);
        self.addr_kind.store(ADDR_KIND_NONE, Ordering::Relaxed);
        let next = s.wrapping_add(2);
        let next_seq = if next == 0 { 2 } else { next };
        self.last_seen_packed.store(
            Self::pack_last_seen(Self::seq_epoch(next_seq), 0),
            Ordering::Relaxed,
        );
        self.seq.store(next_seq, Ordering::Release);
    }

    #[inline]
    fn lookup_direct_by_slot(&self, slot: u32) -> Option<SocketAddr> {
        let s1 = self.seq.load(Ordering::Acquire);
        if s1 == 0 || (s1 & 1) == 1 {
            return None;
        }
        if self.synthetic_slot.load(Ordering::Relaxed) != slot {
            return None;
        }
        let kind = self.addr_kind.load(Ordering::Relaxed);
        let port_scope = self.addr_port_scope.load(Ordering::Relaxed);
        let hi = self.addr_hi.load(Ordering::Relaxed);
        let lo = self.addr_lo.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != s1 {
            return None;
        }
        Self::decode_addr(kind, port_scope, hi, lo)
    }

    #[inline]
    fn lookup_slot_by_direct(&self, from_norm: SocketAddr) -> Option<(u32, u64)> {
        let s1 = self.seq.load(Ordering::Acquire);
        if s1 == 0 || (s1 & 1) == 1 {
            return None;
        }
        let slot = self.synthetic_slot.load(Ordering::Relaxed);
        if slot == 0 {
            return None;
        }
        let kind = self.addr_kind.load(Ordering::Relaxed);
        let port_scope = self.addr_port_scope.load(Ordering::Relaxed);
        let hi = self.addr_hi.load(Ordering::Relaxed);
        let lo = self.addr_lo.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != s1 {
            return None;
        }
        let cached = Self::decode_addr(kind, port_scope, hi, lo)?;
        if cached == from_norm {
            Some((slot, s1))
        } else {
            None
        }
    }

    #[inline]
    fn touch_if_version(&self, expected_seq: u64, now_ms: u64) {
        if expected_seq == 0 || (expected_seq & 1) == 1 {
            return;
        }
        if self.seq.load(Ordering::Relaxed) != expected_seq {
            return;
        }
        let expected_epoch = Self::seq_epoch(expected_seq);
        let target_ms = now_ms.min(LAST_SEEN_MS_MASK);
        let mut cur = self.last_seen_packed.load(Ordering::Relaxed);
        loop {
            if Self::unpack_epoch(cur) != expected_epoch {
                return;
            }
            if target_ms <= Self::unpack_ms(cur) {
                return;
            }
            let next = Self::pack_last_seen(expected_epoch, target_ms);
            match self.last_seen_packed.compare_exchange_weak(
                cur,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn last_seen_ms(&self) -> u64 {
        Self::unpack_ms(self.last_seen_packed.load(Ordering::Relaxed))
    }

    /// Reads the cached `(slot, last_seen_ms)` while holding `SharedPeerTable::inner` read or write
    /// lock so `synthetic_slot` cannot be mutated concurrently.
    #[inline]
    fn current_slot_and_last_seen(&self) -> Option<(u32, u64)> {
        let slot = self.synthetic_slot.load(Ordering::Relaxed);
        if slot == 0 {
            None
        } else {
            Some((slot, self.last_seen_ms()))
        }
    }
}

/// Concurrent peer table combining a wait-free active-direct-peer cache with an `RwLock`-backed
/// [`PeerTable`] so steady-state `DirectUdp` send/recv has zero lock contention.
#[derive(Debug)]
pub struct SharedPeerTable {
    epoch: Instant,
    fast: FastDirectCache,
    has_direct_entries: AtomicBool,
    inner: RwLock<PeerTable>,
}

impl Default for SharedPeerTable {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedPeerTable {
    pub fn new() -> Self {
        let table = PeerTable::new();
        let epoch = table.epoch;
        Self {
            epoch,
            fast: FastDirectCache::default(),
            has_direct_entries: AtomicBool::new(false),
            inner: RwLock::new(table),
        }
    }

    #[inline]
    fn instant_to_ms(&self, now: Instant) -> u64 {
        let ms = now.saturating_duration_since(self.epoch).as_millis();
        u64::try_from(ms)
            .unwrap_or(LAST_SEEN_MS_MASK - 1)
            .min(LAST_SEEN_MS_MASK - 1)
            .saturating_add(1)
    }

    /// Fast-path lookup for outgoing QUIC packets targeting a synthetic peer address.
    ///
    /// Hits the lock-free `FastDirectCache` for the active `DirectUdp` peer and falls back to a
    /// shared `RwLock::read()` otherwise.
    #[inline]
    pub fn resolve_outgoing(&self, synthetic: SocketAddr) -> Option<OutgoingRoute> {
        let slot = synthetic_slot(synthetic)?;
        if let Some(direct) = self.fast.lookup_direct_by_slot(slot) {
            return Some(OutgoingRoute::Direct(direct));
        }
        let guard = self.inner.read().unwrap();
        let rec = guard.lookup_by_addr(&synthetic)?;
        match rec.direct_addr {
            Some(direct) => Some(OutgoingRoute::Direct(direct)),
            None => Some(OutgoingRoute::Relay(rec.fp)),
        }
    }

    /// Fast-path lookup for inbound direct QUIC packets.
    ///
    /// Returns `Some(synthetic_addr)` and records direct liveness atomically if `from` matches a
    /// hole-punched peer or candidate. Returns `None` with zero locks when no hole-punch entries
    /// exist, and hits the lock-free `FastDirectCache` for the active `DirectUdp` peer.
    #[inline]
    pub fn resolve_inbound_direct(
        &self,
        from: SocketAddr,
        now_fn: impl FnOnce() -> Instant,
    ) -> Option<SocketAddr> {
        if !self.has_direct_entries.load(Ordering::Acquire) {
            return None;
        }
        let from_norm = normalize_addr(from);
        if let Some((slot, seq)) = self.fast.lookup_slot_by_direct(from_norm) {
            self.fast.touch_if_version(seq, self.instant_to_ms(now_fn()));
            return Some(slot_to_synthetic(slot));
        }
        let guard = self.inner.read().unwrap();
        let now_ms = self.instant_to_ms(now_fn());
        guard.lookup_inbound_direct_and_touch(from_norm, now_ms)
    }

    /// Registers `fp` and returns `(synthetic_addr, is_new_peer)`.
    ///
    /// Uses a shared read lock when `fp` is already registered (steady-state relayed receive) and
    /// only takes a write lock on the first packet from a new peer.
    pub fn register(&self, fp: [u8; 32]) -> (SocketAddr, bool) {
        {
            let guard = self.inner.read().unwrap();
            if let Some(existing) = guard.lookup_by_fp(&fp) {
                return (existing.synthetic, false);
            }
        }
        let mut guard = self.inner.write().unwrap();
        guard.register(fp)
    }

    /// Returns `None` if `fp` is unknown, `Some(None)` if relayed, `Some(Some(addr))` if direct.
    pub fn peer_direct_addr(&self, fp: &[u8; 32]) -> Option<Option<SocketAddr>> {
        let guard = self.inner.read().unwrap();
        guard.lookup_by_fp(fp).map(|rec| rec.direct_addr)
    }

    /// Registers `peer_fp` if absent and records all valid candidate addresses, returning the
    /// normalized candidates added/observed for probing.
    pub fn register_and_record_candidates(
        &self,
        peer_fp: [u8; 32],
        addrs: &[SocketAddr],
    ) -> Vec<SocketAddr> {
        let mut cands = Vec::with_capacity(addrs.len());
        let mut guard = self.inner.write().unwrap();
        if guard.lookup_by_fp(&peer_fp).is_none() {
            guard.register(peer_fp);
        }
        for &addr in addrs {
            if !addr.ip().is_unspecified() && addr.port() != 0 {
                guard.record_candidate(&peer_fp, addr);
                cands.push(normalize_addr(addr));
            }
        }
        if !guard.by_direct.is_empty() {
            self.has_direct_entries.store(true, Ordering::Release);
        }
        cands
    }

    /// Records an authenticated inbound `\0RMD` ping for `src_fp`.
    ///
    /// Returns `None` if `src_fp` is not registered, `Some(true)` if `from_norm` is already its
    /// active direct address (touching liveness under a shared read lock only), or `Some(false)`
    /// after recording `from_norm` as a candidate.
    pub fn handle_rmd_ping(
        &self,
        src_fp: &[u8; 32],
        from_norm: SocketAddr,
        now: Instant,
    ) -> Option<bool> {
        {
            let guard = self.inner.read().unwrap();
            let rec = guard.lookup_by_fp(src_fp)?;
            if rec.direct_addr == Some(from_norm) {
                let now_ms = guard.instant_to_ms(now);
                rec.direct_last_seen_ms.fetch_max(now_ms, Ordering::Relaxed);
                return Some(true);
            }
        }
        let mut guard = self.inner.write().unwrap();
        let rec = guard.lookup_by_fp(src_fp)?;
        if rec.direct_addr == Some(from_norm) {
            let now_ms = guard.instant_to_ms(now);
            rec.direct_last_seen_ms.fetch_max(now_ms, Ordering::Relaxed);
            return Some(true);
        }
        guard.record_candidate(src_fp, from_norm);
        self.has_direct_entries
            .store(!guard.by_direct.is_empty(), Ordering::Release);
        Some(false)
    }

    /// Promotes or clears `fp`'s direct address, keeping `FastDirectCache` synchronized.
    /// Returns `true` if `direct_addr` changed.
    pub fn set_direct_addr(&self, fp: &[u8; 32], direct: Option<SocketAddr>, now: Instant) -> bool {
        let mut guard = self.inner.write().unwrap();
        let Some((target_slot, prev)) = guard.lookup_by_fp(fp).map(|r| (r.slot, r.direct_addr))
        else {
            return false;
        };

        if let Some((cached_slot, cached_ms)) = self.fast.current_slot_and_last_seen() {
            guard.merge_last_seen_by_slot(cached_slot, cached_ms);
        }

        let next_norm = direct.map(normalize_addr);
        guard.set_direct_addr(fp, next_norm, now);
        self.has_direct_entries
            .store(!guard.by_direct.is_empty(), Ordering::Release);

        if let Some(addr) = next_norm {
            let last_ms = guard
                .lookup_by_fp(fp)
                .map_or(0, |r| r.direct_last_seen_ms.load(Ordering::Relaxed));
            self.fast.set(target_slot, addr, last_ms);
        } else if self
            .fast
            .current_slot_and_last_seen()
            .is_some_and(|(s, _)| s == target_slot)
        {
            if let Some((other_slot, other_addr, other_ms)) = guard.any_direct_entry() {
                self.fast.set(other_slot, other_addr, other_ms);
            } else {
                self.fast.clear();
            }
        }

        prev != next_norm
    }

    /// Snapshot of all currently direct peers and their most recent observed activity time.
    pub fn direct_peers(&self) -> Vec<([u8; 32], SocketAddr, Option<Instant>)> {
        let guard = self.inner.read().unwrap();
        let cached = self.fast.current_slot_and_last_seen();
        guard.direct_peers_with_cache(cached)
    }
}

pub fn normalize_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => SocketAddr::V6(v6),
        },
        other => other,
    }
}

#[inline]
pub fn slot_to_synthetic(slot: u32) -> SocketAddr {
    let ip = Ipv6Addr::new(
        SYNTHETIC_PREFIX_0,
        SYNTHETIC_PREFIX_1,
        0,
        0,
        0,
        0,
        (slot >> 16) as u16,
        (slot & 0xffff) as u16,
    );
    SocketAddr::V6(SocketAddrV6::new(ip, SYNTHETIC_PORT, 0, 0))
}

#[inline]
pub fn synthetic_slot(addr: SocketAddr) -> Option<u32> {
    let SocketAddr::V6(v6) = addr else {
        return None;
    };
    let s = v6.ip().segments();
    if v6.port() == SYNTHETIC_PORT
        && s[0] == SYNTHETIC_PREFIX_0
        && s[1] == SYNTHETIC_PREFIX_1
        && s[2] == 0
        && s[3] == 0
        && s[4] == 0
        && s[5] == 0
    {
        let slot = (u32::from(s[6]) << 16) | u32::from(s[7]);
        if slot != 0 {
            return Some(slot);
        }
    }
    None
}

pub fn is_synthetic_relay_addr(addr: SocketAddr) -> bool {
    synthetic_slot(addr).is_some()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use super::*;

    #[test]
    fn synthetic_addr_mapping_and_direct_lookup() {
        let mut table = PeerTable::default();
        let fp1 = [0x11u8; 32];
        let fp2 = [0x22u8; 32];
        let (a1, new1) = table.register(fp1);
        let (a1_again, new1_again) = table.register(fp1);
        let (a2, _) = table.register(fp2);
        assert!(new1);
        assert!(!new1_again);
        assert_eq!(a1, a1_again);
        assert_ne!(a1, a2);
        assert!(is_synthetic_relay_addr(a1));
        assert!(!is_synthetic_relay_addr("127.0.0.1:7791".parse().unwrap()));

        let direct: SocketAddr = "198.51.100.4:41234".parse().unwrap();
        table.set_direct_addr(&fp1, Some(direct), Instant::now());
        assert_eq!(table.lookup_inbound_direct(direct), Some((a1, fp1)));
        table.set_direct_addr(&fp1, None, Instant::now());
        assert_eq!(table.lookup_by_fp(&fp1).unwrap().direct_addr, None);
    }

    #[test]
    fn shared_peer_table_fast_cache_promotion_fallback_and_multi_peer() {
        let peers = SharedPeerTable::new();
        let fp1 = [0x11u8; 32];
        let fp2 = [0x22u8; 32];

        let direct1: SocketAddr = "198.51.100.10:40001".parse().unwrap();
        let direct1_mapped: SocketAddr = "[::ffff:198.51.100.10]:40001".parse().unwrap();
        let direct2_v6 = SocketAddr::V6(SocketAddrV6::new(
            "fe80::1234:5678".parse().unwrap(),
            50002,
            0,
            7,
        ));

        // Empty table skips locks cleanly.
        assert_eq!(peers.resolve_inbound_direct(direct1, Instant::now), None);

        let (syn1, new1) = peers.register(fp1);
        assert!(new1);
        assert_eq!(peers.register(fp1), (syn1, false));
        assert_eq!(peers.resolve_outgoing(syn1), Some(OutgoingRoute::Relay(fp1)));

        // Promote peer 1 -> fast cache populated.
        let t0 = Instant::now();
        assert!(peers.set_direct_addr(&fp1, Some(direct1), t0));
        assert_eq!(
            peers.resolve_outgoing(syn1),
            Some(OutgoingRoute::Direct(direct1))
        );
        assert_eq!(
            peers.resolve_inbound_direct(direct1_mapped, || t0 + Duration::from_millis(50)),
            Some(syn1)
        );
        let dp = peers.direct_peers();
        assert_eq!(dp.len(), 1);
        assert_eq!(dp[0].0, fp1);
        assert_eq!(dp[0].1, direct1);
        assert!(dp[0].2.unwrap() >= t0 + Duration::from_millis(49));

        // Promote peer 2 (IPv6 with non-zero scope_id) -> peer 2 enters fast cache, peer 1 stays
        // reachable via RwLock read path, and peer 1's fast-cache timestamp was flushed.
        let (syn2, _) = peers.register(fp2);
        let t1 = t0 + Duration::from_millis(100);
        assert!(peers.set_direct_addr(&fp2, Some(direct2_v6), t1));
        assert_eq!(
            peers.resolve_outgoing(syn2),
            Some(OutgoingRoute::Direct(direct2_v6))
        );
        assert_eq!(
            peers.resolve_outgoing(syn1),
            Some(OutgoingRoute::Direct(direct1))
        );
        assert_eq!(
            peers.resolve_inbound_direct(direct2_v6, || t1 + Duration::from_millis(20)),
            Some(syn2)
        );
        assert_eq!(
            peers.resolve_inbound_direct(direct1, || t1 + Duration::from_millis(30)),
            Some(syn1)
        );

        // Demote peer 2 -> fast cache backfills with remaining direct peer 1.
        assert!(peers.set_direct_addr(&fp2, None, t1 + Duration::from_millis(40)));
        assert_eq!(peers.resolve_outgoing(syn2), Some(OutgoingRoute::Relay(fp2)));
        assert_eq!(
            peers.resolve_outgoing(syn1),
            Some(OutgoingRoute::Direct(direct1))
        );
        assert_eq!(
            peers.fast.lookup_direct_by_slot(synthetic_slot(syn1).unwrap()),
            Some(direct1)
        );

        // Demote peer 1 -> fast cache clears.
        assert!(peers.set_direct_addr(&fp1, None, t1 + Duration::from_millis(50)));
        assert_eq!(peers.resolve_outgoing(syn1), Some(OutgoingRoute::Relay(fp1)));
        assert_eq!(
            peers.fast.lookup_direct_by_slot(synthetic_slot(syn1).unwrap()),
            None
        );
    }

    #[test]
    fn shared_peer_table_concurrent_read_write_stress() {
        let peers = Arc::new(SharedPeerTable::new());
        let fps: Vec<[u8; 32]> = (1u8..=4).map(|i| [i; 32]).collect();
        let synthetics: Vec<SocketAddr> = fps.iter().map(|&fp| peers.register(fp).0).collect();
        let valid_v4s: Vec<SocketAddr> = (0u16..8)
            .map(|i| SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, (i + 1) as u8)), 40000 + i))
            .collect();
        let valid_v6s: Vec<SocketAddr> = (0u16..8)
            .map(|i| {
                SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, i + 1),
                    50000 + i,
                    0,
                    0,
                ))
            })
            .collect();
        let all_valid: Vec<SocketAddr> = valid_v4s.iter().chain(valid_v6s.iter()).copied().collect();

        let stop = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::new();

        // 4 concurrent hot-path reader threads hammering lock-free fast cache + RwLock read path.
        for _ in 0..4 {
            let peers = Arc::clone(&peers);
            let synthetics = synthetics.clone();
            let fps = fps.clone();
            let all_valid = all_valid.clone();
            let stop = Arc::clone(&stop);
            handles.push(thread::spawn(move || {
                let mut iters = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    for (idx, &syn) in synthetics.iter().enumerate() {
                        match peers.resolve_outgoing(syn) {
                            Some(OutgoingRoute::Direct(addr)) => {
                                assert!(
                                    all_valid.contains(&addr),
                                    "observed torn/invalid direct address: {addr}"
                                );
                            }
                            Some(OutgoingRoute::Relay(fp)) => assert_eq!(fp, fps[idx]),
                            None => panic!("registered peer disappeared"),
                        }
                    }
                    let probe = all_valid[iters % all_valid.len()];
                    if let Some(syn) = peers.resolve_inbound_direct(probe, Instant::now) {
                        assert!(synthetics.contains(&syn));
                    }
                    let _ = peers.direct_peers();
                    iters += 1;
                }
                assert!(iters > 0);
            }));
        }

        // 2 concurrent writer threads cycling direct promotion, NAT rebind, and relay fallback.
        for w in 0..2usize {
            let peers = Arc::clone(&peers);
            let fps = fps.clone();
            let all_valid = all_valid.clone();
            handles.push(thread::spawn(move || {
                for step in 0..1500usize {
                    let fp = fps[(step + w) % fps.len()];
                    let addr = all_valid[(step * 3 + w) % all_valid.len()];
                    if step % 3 == 0 {
                        peers.set_direct_addr(&fp, None, Instant::now());
                    } else {
                        peers.set_direct_addr(&fp, Some(addr), Instant::now());
                    }
                }
            }));
        }

        // Wait for writers (last 2 handles), then stop readers.
        let writer2 = handles.pop().unwrap();
        let writer1 = handles.pop().unwrap();
        writer1.join().unwrap();
        writer2.join().unwrap();
        stop.store(true, Ordering::Relaxed);
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn fast_direct_cache_stale_seq_cannot_overwrite_reassigned_peer_last_seen() {
        let cache = FastDirectCache::default();
        let addr1: SocketAddr = "198.51.100.11:41001".parse().unwrap();
        let addr2: SocketAddr = "198.51.100.22:41002".parse().unwrap();

        // Publish peer 1 and capture its seqlock version.
        cache.set(1, addr1, 100);
        let (slot1, seq1) = cache.lookup_slot_by_direct(addr1).unwrap();
        assert_eq!(slot1, 1);
        assert_eq!(cache.current_slot_and_last_seen(), Some((1, 100)));

        // Valid touch advances monotonically and ignores smaller timestamps.
        cache.touch_if_version(seq1, 250);
        assert_eq!(cache.current_slot_and_last_seen(), Some((1, 250)));
        cache.touch_if_version(seq1, 150);
        assert_eq!(cache.current_slot_and_last_seen(), Some((1, 250)));

        // Reassign the cache slot to peer 2 with an earlier timestamp.
        cache.set(2, addr2, 50);
        let (slot2, seq2) = cache.lookup_slot_by_direct(addr2).unwrap();
        assert_eq!(slot2, 2);
        assert_ne!(FastDirectCache::seq_epoch(seq1), FastDirectCache::seq_epoch(seq2));
        assert_ne!(
            cache.last_seen_packed.load(Ordering::Relaxed) >> LAST_SEEN_MS_BITS,
            0,
            "packed atomic must carry non-zero upper epoch bits"
        );
        assert_eq!(cache.last_seen_ms(), 50);

        // A stale `expected_seq` from peer 1 must never overwrite peer 2's timestamp.
        cache.touch_if_version(seq1, 999_999);
        assert_eq!(cache.current_slot_and_last_seen(), Some((2, 50)));

        // Even if the `seq` pre-check were bypassed mid-race, the packed-epoch CAS rejects
        // an update targeting peer 1's epoch against peer 2's packed word.
        let prev_seq = cache.seq.swap(seq1, Ordering::Relaxed);
        cache.touch_if_version(seq1, 999_999);
        cache.seq.store(prev_seq, Ordering::Relaxed);
        assert_eq!(cache.current_slot_and_last_seen(), Some((2, 50)));

        // Valid touch with peer 2's version succeeds cleanly.
        cache.touch_if_version(seq2, 400);
        assert_eq!(cache.current_slot_and_last_seen(), Some((2, 400)));

        // After clear(), stale `seq2` cannot pollute the cleared cache.
        cache.clear();
        cache.touch_if_version(seq2, 888_888);
        assert_eq!(cache.current_slot_and_last_seen(), None);
        assert_eq!(cache.last_seen_ms(), 0);
    }
}
