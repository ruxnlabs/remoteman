//! RMR0 and RMD0 wire protocol parser and serializer for `MagicSocket`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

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

pub const RMD_PUNCH_PING: u8 = 0x01;
pub const RMD_PUNCH_PONG: u8 = 0x02;
pub const RMD_HEADER_LEN: usize = 85;
pub const RMD_MAX_PACKET_LEN: usize = MAX_RMR_PACKET;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RmdPacket {
    Ping {
        src_fp: [u8; 32],
        dst_fp: [u8; 32],
        tx_id: [u8; 16],
        scheme: u16,
        cert_der: Vec<u8>,
        sig: Vec<u8>,
    },
    Pong {
        src_fp: [u8; 32],
        dst_fp: [u8; 32],
        tx_id: [u8; 16],
        scheme: u16,
        cert_der: Vec<u8>,
        sig: Vec<u8>,
    },
}

pub fn rmd_transcript(kind: u8, src_fp: &[u8; 32], dst_fp: &[u8; 32], tx_id: &[u8; 16]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(14 + 1 + 32 + 32 + 16);
    msg.extend_from_slice(b"remoteman-rmd0");
    msg.push(kind);
    msg.extend_from_slice(src_fp);
    msg.extend_from_slice(dst_fp);
    msg.extend_from_slice(tx_id);
    msg
}

pub fn encode_rmd_ping(
    src_fp: &[u8; 32],
    dst_fp: &[u8; 32],
    tx_id: &[u8; 16],
    scheme: u16,
    cert_der: &[u8],
    sig: &[u8],
) -> Result<Vec<u8>> {
    encode_rmd(RMD_PUNCH_PING, src_fp, dst_fp, tx_id, scheme, cert_der, sig)
}

pub fn encode_rmd_pong(
    src_fp: &[u8; 32],
    dst_fp: &[u8; 32],
    tx_id: &[u8; 16],
    scheme: u16,
    cert_der: &[u8],
    sig: &[u8],
) -> Result<Vec<u8>> {
    encode_rmd(RMD_PUNCH_PONG, src_fp, dst_fp, tx_id, scheme, cert_der, sig)
}

fn encode_rmd(
    kind: u8,
    src_fp: &[u8; 32],
    dst_fp: &[u8; 32],
    tx_id: &[u8; 16],
    scheme: u16,
    cert_der: &[u8],
    sig: &[u8],
) -> Result<Vec<u8>> {
    let total = RMD_HEADER_LEN + 2 + 2 + cert_der.len() + 2 + sig.len();
    ensure!(total <= RMD_MAX_PACKET_LEN, "RMD0 packet exceeds {RMD_MAX_PACKET_LEN} bytes");
    let cert_len = u16::try_from(cert_der.len()).map_err(|_| anyhow::anyhow!("cert too large"))?;
    let sig_len = u16::try_from(sig.len()).map_err(|_| anyhow::anyhow!("sig too large"))?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&RMD_MAGIC);
    out.push(kind);
    out.extend_from_slice(src_fp);
    out.extend_from_slice(dst_fp);
    out.extend_from_slice(tx_id);
    out.extend_from_slice(&scheme.to_le_bytes());
    out.extend_from_slice(&cert_len.to_le_bytes());
    out.extend_from_slice(cert_der);
    out.extend_from_slice(&sig_len.to_le_bytes());
    out.extend_from_slice(sig);
    Ok(out)
}

pub fn parse_rmd(buf: &[u8]) -> Result<RmdPacket> {
    ensure!(
        buf.len() >= RMD_HEADER_LEN + 6 && buf.len() <= RMD_MAX_PACKET_LEN,
        "invalid RMD0 packet length {}",
        buf.len()
    );
    ensure!(buf[..4] == RMD_MAGIC, "bad RMD0 magic");
    let mut src_fp = [0u8; 32];
    let mut dst_fp = [0u8; 32];
    let mut tx_id = [0u8; 16];
    src_fp.copy_from_slice(&buf[5..37]);
    dst_fp.copy_from_slice(&buf[37..69]);
    tx_id.copy_from_slice(&buf[69..85]);
    let (scheme_bytes, rest) = take_array::<2>(&buf[85..])?;
    let scheme = u16::from_le_bytes(scheme_bytes);
    let (cert_der, rest) = take_u16_slice(rest)?;
    let (sig, rest) = take_u16_slice(rest)?;
    ensure!(rest.is_empty(), "trailing bytes in RMD0 packet");
    ensure!(!cert_der.is_empty() && !sig.is_empty(), "unsigned RMD0 packet");
    match buf[4] {
        RMD_PUNCH_PING => Ok(RmdPacket::Ping {
            src_fp,
            dst_fp,
            tx_id,
            scheme,
            cert_der: cert_der.to_vec(),
            sig: sig.to_vec(),
        }),
        RMD_PUNCH_PONG => Ok(RmdPacket::Pong {
            src_fp,
            dst_fp,
            tx_id,
            scheme,
            cert_der: cert_der.to_vec(),
            sig: sig.to_vec(),
        }),
        other => bail!("unknown RMD0 type {other:#04x}"),
    }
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

pub fn encode_peer_addrs(peer_fp: &[u8; 32], addrs: &[SocketAddr]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + 33 + addrs.len() * 19);
    out.extend_from_slice(&RMR_MAGIC);
    out.push(MSG_PEER_ADDRS);
    out.extend_from_slice(peer_fp);
    let idx = out.len();
    out.push(0);
    let mut written = 0u8;
    for &addr in addrs.iter().take(u8::MAX as usize) {
        let need = if addr.is_ipv4() { 7 } else { 19 };
        if out.len() + need > MAX_RMR_PACKET {
            break;
        }
        match addr.ip() {
            IpAddr::V4(v4) => {
                out.push(4);
                out.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                out.push(6);
                out.extend_from_slice(&v6.octets());
            }
        }
        out.extend_from_slice(&addr.port().to_le_bytes());
        written += 1;
    }
    out[idx] = written;
    out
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
    fn demux_and_rmd_roundtrip() {
        let mut data_pkt = vec![0u8; DATA_HEADER_LEN + 4];
        data_pkt[..4].copy_from_slice(&RMR_MAGIC);
        data_pkt[4] = MSG_DATA;
        assert_eq!(classify_datagram(&data_pkt), DemuxKind::RmrData);
        assert_eq!(
            classify_datagram(&encode_keepalive()),
            DemuxKind::RmrControl
        );

        let src = [0x11u8; 32];
        let dst = [0x22u8; 32];
        let tx = [0x33u8; 16];
        let cert = vec![0xAA; 12];
        let sig = vec![0xBB; 16];
        let ping = encode_rmd_ping(&src, &dst, &tx, 0x0807, &cert, &sig).unwrap();
        assert_eq!(classify_datagram(&ping), DemuxKind::RmdProbe);
        assert_eq!(
            parse_rmd(&ping).unwrap(),
            RmdPacket::Ping {
                src_fp: src,
                dst_fp: dst,
                tx_id: tx,
                scheme: 0x0807,
                cert_der: cert.clone(),
                sig: sig.clone(),
            }
        );
        let pong = encode_rmd_pong(&dst, &src, &tx, 0x0807, &cert, &sig).unwrap();
        assert_eq!(
            parse_rmd(&pong).unwrap(),
            RmdPacket::Pong {
                src_fp: dst,
                dst_fp: src,
                tx_id: tx,
                scheme: 0x0807,
                cert_der: cert,
                sig,
            }
        );
        assert_eq!(
            classify_datagram(&[0xc0, 0x00, 0x00, 0x01]),
            DemuxKind::Quic
        );
    }
}
