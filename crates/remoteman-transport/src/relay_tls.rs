//! TLS 1.3 over TCP fallback transport and bounded drop-oldest queues for `MagicSocket`.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Waker;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::identity::{fingerprint, sign_pkcs8};
use crate::magic::RelayState;
use crate::relay_wire::{
    HEADER_LEN, MAX_RMR_PACKET, RmrPacket, auth_transcript, encode_auth, encode_hello,
    encode_keepalive, parse_rmr,
};

pub const RELAY_ALPN: &[u8] = b"rm-relay-v0";
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;
const TLS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);

#[derive(Debug)]
struct OutboundInner {
    buf: VecDeque<Vec<u8>>,
    closed: bool,
}

#[derive(Debug, Clone)]
pub struct DropOldestQueue {
    capacity: usize,
    inner: Arc<(Mutex<OutboundInner>, Notify)>,
}

impl Default for DropOldestQueue {
    fn default() -> Self {
        Self::new(DEFAULT_QUEUE_CAPACITY)
    }
}

impl DropOldestQueue {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            inner: Arc::new((
                Mutex::new(OutboundInner {
                    buf: VecDeque::with_capacity(cap),
                    closed: false,
                }),
                Notify::new(),
            )),
        }
    }

    pub fn push(&self, item: Vec<u8>) {
        let (lock, notify) = &*self.inner;
        {
            let mut guard = lock.lock().unwrap();
            if guard.closed {
                return;
            }
            if guard.buf.len() >= self.capacity {
                guard.buf.pop_front();
            }
            guard.buf.push_back(item);
        }
        notify.notify_one();
    }

    pub async fn pop(&self) -> Option<Vec<u8>> {
        let (lock, notify) = &*self.inner;
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = lock.lock().unwrap();
                if let Some(item) = guard.buf.pop_front() {
                    return Some(item);
                }
                if guard.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    pub fn clear(&self) {
        self.inner.0.lock().unwrap().buf.clear();
    }

    pub fn close(&self) {
        let (lock, notify) = &*self.inner;
        lock.lock().unwrap().closed = true;
        notify.notify_waiters();
    }
}

#[derive(Debug, Default)]
struct InboundInner {
    buf: VecDeque<Vec<u8>>,
    waker: Option<Waker>,
}

#[derive(Debug, Clone)]
pub struct TlsInboundQueue {
    capacity: usize,
    has_items: Arc<AtomicBool>,
    inner: Arc<Mutex<InboundInner>>,
}

impl Default for TlsInboundQueue {
    fn default() -> Self {
        Self::new(DEFAULT_QUEUE_CAPACITY)
    }
}

impl TlsInboundQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            has_items: Arc::new(AtomicBool::new(false)),
            inner: Arc::new(Mutex::new(InboundInner::default())),
        }
    }

    pub fn push(&self, pkt: Vec<u8>) {
        let waker = {
            let mut guard = self.inner.lock().unwrap();
            if guard.buf.len() >= self.capacity {
                guard.buf.pop_front();
            }
            guard.buf.push_back(pkt);
            self.has_items.store(true, Ordering::Release);
            guard.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    pub fn try_pop(&self) -> Option<Vec<u8>> {
        if !self.has_items.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = self.inner.lock().unwrap();
        let item = guard.buf.pop_front();
        if guard.buf.is_empty() {
            self.has_items.store(false, Ordering::Release);
        }
        item
    }

    pub fn register_waker(&self, waker: &Waker) {
        let mut guard = self.inner.lock().unwrap();
        let replace = guard.waker.as_ref().is_none_or(|w| !w.will_wake(waker));
        if replace {
            guard.waker = Some(waker.clone());
        }
    }
}

#[derive(Debug)]
struct PinnedServerCert {
    expected_fp: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedServerCert {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if fingerprint(cert.as_ref()) == self.expected_fp {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "relay TLS certificate fingerprint mismatch".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub async fn connect_tls_relay(
    addr: SocketAddr,
    server_name: Option<&str>,
    cert_fp_pin: Option<&str>,
) -> Result<TlsStream<TcpStream>> {
    let tcp = tokio::time::timeout(TLS_CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .context("timed out connecting TCP to relay")?
        .with_context(|| format!("connect TCP to relay {addr}"))?;
    let _ = tcp.set_nodelay(true);

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?;
    let mut cfg = if let Some(pin) = cert_fp_pin {
        let expected_fp = pin.trim().to_ascii_lowercase();
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedServerCert {
                expected_fp,
                provider,
            }))
            .with_no_client_auth()
    } else {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    cfg.alpn_protocols = vec![RELAY_ALPN.to_vec()];

    let sni_host = server_name
        .and_then(|s| {
            let s = s.trim();
            if let Some(rest) = s.strip_prefix('[') {
                rest.split(']').next()
            } else if s.matches(':').count() == 1 {
                s.split(':').next()
            } else {
                Some(s)
            }
        })
        .filter(|s| !s.is_empty())
        .unwrap_or("remoteman-relay");
    let server_name = ServerName::try_from(sni_host.to_owned())
        .unwrap_or_else(|_| ServerName::IpAddress(addr.ip().into()));

    let connector = TlsConnector::from(Arc::new(cfg));
    tokio::time::timeout(TLS_CONNECT_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .context("timed out during TLS handshake with relay")?
        .context("TLS handshake with relay failed")
}

async fn write_tls_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, pkt: &[u8]) -> Result<()> {
    let len = u16::try_from(pkt.len()).context("frame exceeds u16")?;
    writer.write_all(&len.to_le_bytes()).await?;
    writer.write_all(pkt).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_tls_frame<R: AsyncReadExt + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 2];
    reader.read_exact(&mut len_buf).await?;
    let len = u16::from_le_bytes(len_buf) as usize;
    anyhow::ensure!(
        (HEADER_LEN..=MAX_RMR_PACKET).contains(&len),
        "invalid framed RMR0 length {len}"
    );
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

#[allow(clippy::too_many_arguments)]
pub async fn run_tls_session(
    tls_addr: SocketAddr,
    server_name: Option<&str>,
    cert_fp_pin: Option<&str>,
    cert_der: &[u8],
    token: &[u8],
    key_der: &[u8],
    outbound: &DropOldestQueue,
    inbound: &TlsInboundQueue,
    state_tx: &watch::Sender<RelayState>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<()> {
    let mut tls = connect_tls_relay(tls_addr, server_name, cert_fp_pin).await?;
    let hello = encode_hello(cert_der, token)?;
    write_tls_frame(&mut tls, &hello).await?;

    let challenge = tokio::time::timeout(TLS_CONNECT_TIMEOUT, read_tls_frame(&mut tls))
        .await
        .context("timed out waiting for TLS CHALLENGE")??;
    let (nonce, observed) = match parse_rmr(&challenge)? {
        RmrPacket::Challenge { nonce, observed } => (nonce, observed),
        RmrPacket::AuthErr { code, message } => bail!("code {code}: {message}"),
        other => bail!("unexpected TLS handshake packet {other:?}"),
    };
    let sig = sign_pkcs8(key_der, &auth_transcript(&nonce, tls_addr))?;
    write_tls_frame(&mut tls, &encode_auth(&nonce, &sig)?).await?;

    let auth_resp = tokio::time::timeout(TLS_CONNECT_TIMEOUT, read_tls_frame(&mut tls))
        .await
        .context("timed out waiting for TLS AUTH_OK")??;
    let ttl_secs = match parse_rmr(&auth_resp)? {
        RmrPacket::AuthOk { ttl_secs } => ttl_secs,
        RmrPacket::AuthErr { code, message } => bail!("code {code}: {message}"),
        other => bail!("unexpected TLS auth packet {other:?}"),
    };

    outbound.clear();
    let _ = state_tx.send(RelayState::Authenticated {
        observed,
        ttl_secs,
        via_tls: true,
    });

    let (mut reader, mut writer) = tokio::io::split(tls);
    let inbound_rx = inbound.clone();
    // Run frame reads in a dedicated task so `tokio::select!` never cancels `read_exact` mid-frame.
    let mut reader_task = tokio::spawn(async move {
        loop {
            let raw = read_tls_frame(&mut reader).await?;
            match parse_rmr(&raw) {
                Ok(RmrPacket::Data { .. }) => inbound_rx.push(raw),
                Ok(RmrPacket::AuthErr { code, message }) => bail!("code {code}: {message}"),
                _ => {}
            }
        }
    });

    let refresh_every = Duration::from_secs(((ttl_secs as u64).max(16) * 3) / 4);
    let started = Instant::now();
    let mut ka_tick = tokio::time::interval(KEEPALIVE_INTERVAL);
    ka_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ka_tick.tick().await;

    let loop_res: Result<()> = loop {
        tokio::select! {
            biased;
            res = shutdown.changed() => {
                if res.is_err() || *shutdown.borrow() {
                    break Ok(());
                }
            }
            res = &mut reader_task => {
                break match res {
                    Ok(r) => r,
                    Err(e) if e.is_cancelled() => Ok(()),
                    Err(e) => Err(e.into()),
                };
            }
            _ = ka_tick.tick() => {
                if let Err(e) = write_tls_frame(&mut writer, &encode_keepalive()).await {
                    break Err(e);
                }
                if started.elapsed() >= refresh_every {
                    break Ok(());
                }
            }
            pkt = outbound.pop() => {
                let Some(pkt) = pkt else { break Ok(()) };
                if let Err(e) = write_tls_frame(&mut writer, &pkt).await {
                    break Err(e);
                }
            }
        }
    };
    reader_task.abort();
    loop_res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn outbound_queue_drops_oldest() {
        let q = DropOldestQueue::new(2);
        q.push(vec![1]);
        q.push(vec![2]);
        q.push(vec![3]);
        assert_eq!(q.pop().await, Some(vec![2]));
        assert_eq!(q.pop().await, Some(vec![3]));
        q.close();
        assert_eq!(q.pop().await, None);
    }

    #[test]
    fn inbound_queue_drops_oldest() {
        let q = TlsInboundQueue::new(2);
        q.push(vec![10]);
        q.push(vec![20]);
        q.push(vec![30]);
        assert_eq!(q.try_pop(), Some(vec![20]));
        assert_eq!(q.try_pop(), Some(vec![30]));
        assert_eq!(q.try_pop(), None);
    }
}
