//! RMR0 wire protocol helpers, peer table, and reserved `\0RMD` demux constants.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

use anyhow::{Result, bail, ensure};

pub const RMR_MAGIC: [u8; 4] = [0x00, b'R', b'M', b'R'];
pub const RMD_MAGIC: [u8; 4] = [0x00, b'R', b'M', b'D'];
pub const MAX_RMR_PACKET: usize = 1500;
pub const HEADER_LEN: usize = 5;
pub const DATA_HEADER_LEN: usize = 37;

pub const MSG_HELLO: u8 = 0x01;
pub const MSG_CHALLENGE: u8 = 0x02;
pub const MSG_AUTH: u8 = 0x03;
pub const MSG_AUTH_OK: u8 = 0x04;
pub const MSG_AUTH_ERR: u8 = 0x05;
pub const MSG_DATA: u8 = 0x10;
pub const MSG_PEER_ADDRS: u8 = 0x11;
pub const MSG_KEEPALIVE: u8 = 0x12;

const SYNTHETIC_PREFIX_0: u16 = 0xfd00;
const SYNTHETIC_PREFIX_1: u16 = 0x726d;
const SYNTHETIC_PORT: u16 = 7791;

#[derive(Debug, Clone)]
pub struct PeerRecord {
    pub fp: [u8; 32],
    pub synthetic: SocketAddr,
    /// Direct peer socket address when known, bypassing the relay.
    pub direct_addr: Option<SocketAddr>,
}

#[derive(Debug, Default)]
pub struct PeerTable {
    next_slot: u32,
    by_fp: HashMap<[u8; 32], PeerRecord>,
    by_addr: HashMap<SocketAddr, [u8; 32]>,
}

impl PeerTable {
    pub fn register(&mut self, fp: [u8; 32]) -> SocketAddr {
        if let Some(existing) = self.by_fp.get(&fp) {
            return existing.synthetic;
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
            },
        );
        synthetic
    }

    pub fn lookup_by_addr(&self, addr: &SocketAddr) -> Option<&PeerRecord> {
        let fp = self.by_addr.get(addr)?;
        self.by_fp.get(fp)
    }

    #[cfg(test)]
    pub fn lookup_by_fp(&self, fp: &[u8; 32]) -> Option<&PeerRecord> {
        self.by_fp.get(fp)
    }

    pub fn set_direct_addr(&mut self, fp: &[u8; 32], direct: Option<SocketAddr>) {
        if let Some(rec) = self.by_fp.get_mut(fp) {
            rec.direct_addr = direct;
        }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemuxKind {
    Quic,
    RmrData,
    RmrControl,
    RmdProbe,
}

pub fn classify_datagram(pkt: &[u8]) -> DemuxKind {
    if pkt.len() >= 4 && pkt[..4] == RMR_MAGIC {
        if pkt.len() >= DATA_HEADER_LEN && pkt[4] == MSG_DATA {
            DemuxKind::RmrData
        } else {
            DemuxKind::RmrControl
        }
    } else if pkt.len() >= 4 && pkt[..4] == RMD_MAGIC {
        DemuxKind::RmdProbe
    } else {
        DemuxKind::Quic
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RmrPacket<'a> {
    Hello {
        cert_der: &'a [u8],
        token: &'a [u8],
    },
    Challenge {
        nonce: [u8; 32],
        observed: SocketAddr,
    },
    Auth {
        nonce: [u8; 32],
        sig: &'a [u8],
    },
    AuthOk {
        ttl_secs: u32,
    },
    AuthErr {
        code: u8,
        message: &'a str,
    },
    Data {
        peer_fp: [u8; 32],
        payload: &'a [u8],
    },
    PeerAddrs {
        peer_fp: [u8; 32],
        addrs: Vec<SocketAddr>,
    },
    Keepalive,
}

pub fn auth_transcript(nonce: &[u8; 32], relay_addr: SocketAddr) -> Vec<u8> {
    let addr_str = relay_addr.to_string();
    let mut out = Vec::with_capacity(12 + 32 + addr_str.len());
    out.extend_from_slice(b"rm-relay-v0\n");
    out.extend_from_slice(nonce);
    out.extend_from_slice(addr_str.as_bytes());
    out
}

pub fn parse_rmr(buf: &[u8]) -> Result<RmrPacket<'_>> {
    ensure!(
        buf.len() <= MAX_RMR_PACKET,
        "packet exceeds {MAX_RMR_PACKET}"
    );
    ensure!(buf.len() >= HEADER_LEN, "packet too short");
    ensure!(buf[..4] == RMR_MAGIC, "bad RMR0 magic");
    let body = &buf[HEADER_LEN..];
    match buf[4] {
        MSG_HELLO => {
            let (cert_der, rest) = take_u16_slice(body)?;
            let (token, rest) = take_u16_slice(rest)?;
            ensure!(rest.is_empty(), "trailing bytes in HELLO");
            Ok(RmrPacket::Hello { cert_der, token })
        }
        MSG_CHALLENGE => {
            let (nonce, rest) = take_array::<32>(body)?;
            let (observed, rest) = take_addr(rest)?;
            ensure!(rest.is_empty(), "trailing bytes in CHALLENGE");
            Ok(RmrPacket::Challenge { nonce, observed })
        }
        MSG_AUTH => {
            let (nonce, rest) = take_array::<32>(body)?;
            let (sig, rest) = take_u16_slice(rest)?;
            ensure!(rest.is_empty(), "trailing bytes in AUTH");
            Ok(RmrPacket::Auth { nonce, sig })
        }
        MSG_AUTH_OK => {
            let (ttl, rest) = take_array::<4>(body)?;
            ensure!(rest.is_empty(), "trailing bytes in AUTH_OK");
            Ok(RmrPacket::AuthOk {
                ttl_secs: u32::from_le_bytes(ttl),
            })
        }
        MSG_AUTH_ERR => {
            ensure!(!body.is_empty(), "short AUTH_ERR");
            let code = body[0];
            let (msg_bytes, rest) = take_u16_slice(&body[1..])?;
            ensure!(rest.is_empty(), "trailing bytes in AUTH_ERR");
            let message = std::str::from_utf8(msg_bytes)?;
            Ok(RmrPacket::AuthErr { code, message })
        }
        MSG_DATA => {
            let (peer_fp, payload) = take_array::<32>(body)?;
            Ok(RmrPacket::Data { peer_fp, payload })
        }
        MSG_PEER_ADDRS => {
            let (peer_fp, rest) = take_array::<32>(body)?;
            ensure!(!rest.is_empty(), "short PEER_ADDRS");
            let count = rest[0] as usize;
            let mut rest = &rest[1..];
            let mut addrs = Vec::with_capacity(count.min(16));
            for _ in 0..count {
                let (addr, next) = take_addr(rest)?;
                addrs.push(addr);
                rest = next;
            }
            ensure!(rest.is_empty(), "trailing bytes in PEER_ADDRS");
            Ok(RmrPacket::PeerAddrs { peer_fp, addrs })
        }
        MSG_KEEPALIVE => {
            ensure!(body.is_empty(), "non-empty KEEPALIVE");
            Ok(RmrPacket::Keepalive)
        }
        other => bail!("unknown RMR0 message type {other:#04x}"),
    }
}

pub fn encode_hello(cert_der: &[u8], token: &[u8]) -> Result<Vec<u8>> {
    let total = HEADER_LEN + 2 + cert_der.len() + 2 + token.len();
    ensure!(
        total <= MAX_RMR_PACKET,
        "HELLO exceeds {MAX_RMR_PACKET} bytes"
    );
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&RMR_MAGIC);
    out.push(MSG_HELLO);
    out.extend_from_slice(&(cert_der.len() as u16).to_le_bytes());
    out.extend_from_slice(cert_der);
    out.extend_from_slice(&(token.len() as u16).to_le_bytes());
    out.extend_from_slice(token);
    Ok(out)
}

pub fn encode_auth(nonce: &[u8; 32], sig: &[u8]) -> Result<Vec<u8>> {
    let total = HEADER_LEN + 32 + 2 + sig.len();
    ensure!(
        total <= MAX_RMR_PACKET,
        "AUTH exceeds {MAX_RMR_PACKET} bytes"
    );
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&RMR_MAGIC);
    out.push(MSG_AUTH);
    out.extend_from_slice(nonce);
    out.extend_from_slice(&(sig.len() as u16).to_le_bytes());
    out.extend_from_slice(sig);
    Ok(out)
}

pub fn encode_data_into(
    peer_fp: &[u8; 32],
    payload: &[u8],
    out: &mut [u8; MAX_RMR_PACKET],
) -> Result<usize> {
    let total = DATA_HEADER_LEN + payload.len();
    ensure!(
        total <= MAX_RMR_PACKET,
        "DATA packet ({total}B) exceeds {MAX_RMR_PACKET}B"
    );
    out[..4].copy_from_slice(&RMR_MAGIC);
    out[4] = MSG_DATA;
    out[5..DATA_HEADER_LEN].copy_from_slice(peer_fp);
    out[DATA_HEADER_LEN..total].copy_from_slice(payload);
    Ok(total)
}

pub const fn encode_keepalive() -> [u8; HEADER_LEN] {
    [
        RMR_MAGIC[0],
        RMR_MAGIC[1],
        RMR_MAGIC[2],
        RMR_MAGIC[3],
        MSG_KEEPALIVE,
    ]
}

fn take_array<const N: usize>(buf: &[u8]) -> Result<([u8; N], &[u8])> {
    ensure!(buf.len() >= N, "truncated RMR0 field");
    let mut arr = [0u8; N];
    arr.copy_from_slice(&buf[..N]);
    Ok((arr, &buf[N..]))
}

fn take_u16_slice(buf: &[u8]) -> Result<(&[u8], &[u8])> {
    let (len_bytes, rest) = take_array::<2>(buf)?;
    let len = u16::from_le_bytes(len_bytes) as usize;
    ensure!(rest.len() >= len, "truncated RMR0 slice");
    Ok((&rest[..len], &rest[len..]))
}

fn take_addr(buf: &[u8]) -> Result<(SocketAddr, &[u8])> {
    ensure!(!buf.is_empty(), "missing IP version");
    match buf[0] {
        4 => {
            let (ip, rest) = take_array::<4>(&buf[1..])?;
            let (port, rest) = take_array::<2>(rest)?;
            Ok((
                SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), u16::from_le_bytes(port)),
                rest,
            ))
        }
        6 => {
            let (ip, rest) = take_array::<16>(&buf[1..])?;
            let (port, rest) = take_array::<2>(rest)?;
            Ok((
                SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip)), u16::from_le_bytes(port)),
                rest,
            ))
        }
        v => bail!("unknown IP version {v}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_addr_mapping_and_detection() {
        let mut table = PeerTable::default();
        let fp1 = [0x11u8; 32];
        let fp2 = [0x22u8; 32];
        let a1 = table.register(fp1);
        let a2 = table.register(fp2);
        assert_ne!(a1, a2);
        assert_eq!(table.register(fp1), a1);
        assert!(is_synthetic_relay_addr(a1));
        assert!(is_synthetic_relay_addr(a2));
        assert!(!is_synthetic_relay_addr("127.0.0.1:7791".parse().unwrap()));
        assert!(!is_synthetic_relay_addr("[::1]:7791".parse().unwrap()));
        assert_eq!(table.lookup_by_addr(&a1).unwrap().fp, fp1);
        assert_eq!(table.lookup_by_fp(&fp2).unwrap().synthetic, a2);
    }

    #[test]
    fn demux_classifies_rmr_rmd_and_quic() {
        let mut data_pkt = vec![0u8; DATA_HEADER_LEN + 4];
        data_pkt[..4].copy_from_slice(&RMR_MAGIC);
        data_pkt[4] = MSG_DATA;
        assert_eq!(classify_datagram(&data_pkt), DemuxKind::RmrData);

        let ka = encode_keepalive();
        assert_eq!(classify_datagram(&ka), DemuxKind::RmrControl);

        let mut rmd = vec![0u8; 16];
        rmd[..4].copy_from_slice(&RMD_MAGIC);
        assert_eq!(classify_datagram(&rmd), DemuxKind::RmdProbe);

        assert_eq!(
            classify_datagram(&[0xc0, 0x00, 0x00, 0x01]),
            DemuxKind::Quic
        );
    }
}
