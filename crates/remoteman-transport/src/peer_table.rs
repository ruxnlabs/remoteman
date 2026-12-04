//! Synthetic peer address table and direct UDP promotion/fallback tracking.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::time::Instant;

const SYNTHETIC_PREFIX_0: u16 = 0xfd00;
const SYNTHETIC_PREFIX_1: u16 = 0x726d;
const SYNTHETIC_PORT: u16 = 7791;

#[derive(Debug, Clone)]
pub struct PeerRecord {
    pub fp: [u8; 32],
    pub synthetic: SocketAddr,
    /// Direct peer socket address when hole-punching succeeds, bypassing the relay.
    pub direct_addr: Option<SocketAddr>,
    pub direct_last_seen: Option<Instant>,
    pub candidates: Vec<SocketAddr>,
}

#[derive(Debug, Default)]
pub struct PeerTable {
    next_slot: u32,
    by_fp: HashMap<[u8; 32], PeerRecord>,
    by_addr: HashMap<SocketAddr, [u8; 32]>,
    by_direct: HashMap<SocketAddr, [u8; 32]>,
}

impl PeerTable {
    /// Registers `fp` and returns `(synthetic_addr, is_new_peer)`.
    pub fn register(&mut self, fp: [u8; 32]) -> (SocketAddr, bool) {
        if let Some(existing) = self.by_fp.get(&fp) {
            return (existing.synthetic, false);
        }
        self.next_slot = self.next_slot.wrapping_add(1).max(1);
        let slot = self.next_slot;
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
        let synthetic = SocketAddr::V6(SocketAddrV6::new(ip, SYNTHETIC_PORT, 0, 0));
        self.by_addr.insert(synthetic, fp);
        self.by_fp.insert(
            fp,
            PeerRecord {
                fp,
                synthetic,
                direct_addr: None,
                direct_last_seen: None,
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
            rec.direct_last_seen = Some(now);
            if !rec.candidates.contains(&norm) && rec.candidates.len() < 8 {
                rec.candidates.push(norm);
            }
            self.by_direct.insert(norm, *fp);
        } else {
            rec.direct_last_seen = None;
        }
    }

    pub fn touch_direct(&mut self, fp: &[u8; 32], now: Instant) {
        if let Some(rec) = self.by_fp.get_mut(fp) {
            rec.direct_last_seen = Some(now);
        }
    }

    /// Maps an inbound direct-UDP packet back to the peer's synthetic address so QUIC sees
    /// a stable remote address across relay -> direct upgrades.
    pub fn lookup_inbound_direct(&self, from: SocketAddr) -> Option<(SocketAddr, [u8; 32])> {
        let norm = normalize_addr(from);
        let fp = self.by_direct.get(&norm)?;
        let rec = self.by_fp.get(fp)?;
        Some((rec.synthetic, *fp))
    }

    pub fn direct_peers(&self) -> Vec<([u8; 32], SocketAddr, Option<Instant>)> {
        self.by_fp
            .values()
            .filter_map(|r| r.direct_addr.map(|d| (r.fp, d, r.direct_last_seen)))
            .collect()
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

pub fn is_synthetic_relay_addr(addr: SocketAddr) -> bool {
    let SocketAddr::V6(v6) = addr else {
        return false;
    };
    let s = v6.ip().segments();
    v6.port() == SYNTHETIC_PORT
        && s[0] == SYNTHETIC_PREFIX_0
        && s[1] == SYNTHETIC_PREFIX_1
        && s[2] == 0
        && s[3] == 0
        && s[4] == 0
        && s[5] == 0
        && (s[6] != 0 || s[7] != 0)
}

#[cfg(test)]
mod tests {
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
}
