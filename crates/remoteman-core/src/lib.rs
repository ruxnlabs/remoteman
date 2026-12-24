//! The remoteman core, shared by every client and host.
//!
//! This file is the client role. It owns the connection: pairing, the hello, putting video back
//! together, asking for keyframes after a loss, and the clock exchange. The app around it
//! decodes and shows the frames it is handed, and passes input in. The host role is in
//! [`host`], and both as a C interface in [`ffi`].

pub mod blob;
pub mod clock;
mod cursor_feedback;
pub mod ffi;
pub mod ffi_relay;
pub mod host;
pub mod host_wan;
mod input_preview;
pub use input_preview::InputMode;
mod join;
pub mod pacer;
pub mod permissions;
pub mod rate;
pub mod second_factor;
#[cfg(target_vendor = "apple")]
pub mod sound_decode;
// Updates, in a crate of their own (Remoteman Host on Linux has it without the rest).
pub use remoteman_update as update;
pub mod receive;
// The relay talks over a Unix socket.
#[cfg(unix)]
pub mod relay;
pub mod wan_input;
pub mod wan_relay;
pub use wan_relay::{ConnectionPath, PairLink, RelayConfig, RelayStatus, parse_pair_link};

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
pub use remoteman_proto::control::{Chroma, Codec, Display, Mode, Placement, Side};
pub use remoteman_proto::input::{Button, Event, PenPhase, TouchPhase};
pub use remoteman_proto::keys;
pub use remoteman_proto::{PORT, PROTO};
use remoteman_proto::control::{
    CAP_FEC_INTERLEAVED, CAP_FRAG_NACK, CAP_GAMING_HINT, CAP_LOST_DGRAM, CAP_SOUND_RED,
    CAP_VSYNC_PHASE, CAP_WAN_FEEDBACK,
};
use remoteman_proto::video::{
    CursorAt, Fragment, InterleavedParity, KIND_CURSOR, KIND_FRAME_TIMING, KIND_PARITY,
    KIND_PARITY_INTERLEAVED, KIND_VIDEO, KIND_VIDEO2, Parity, PushOutcome, Reassembler,
};
pub use blob::{BlobEvent, BlobSender};
pub use remoteman_proto::control::Message;
pub use remoteman_proto::media::{self, Packet};
pub use remoteman_proto::video::{Frame, FrameTiming};
use remoteman_transport::{
    Connection, Endpoint, Expect, Identity, MagicSocket, TransportTelemetry, is_tailnet_or_vpn_ip,
    read_message, safe_max_datagram_payload, write_message,
};
pub use remoteman_transport::{WanRelay, parse_fingerprint};

/// WAN gaming capability tokens advertised by this client to compatible hosts.
pub const CLIENT_WAN_CAPABILITIES: &[&str] = &[
    CAP_FEC_INTERLEAVED,
    CAP_LOST_DGRAM,
    CAP_VSYNC_PHASE,
    CAP_SOUND_RED,
    CAP_WAN_FEEDBACK,
    CAP_GAMING_HINT,
    CAP_FRAG_NACK,
];

fn client_wan_capabilities(supports_sound_red: bool) -> Vec<String> {
    CLIENT_WAN_CAPABILITIES
        .iter()
        .copied()
        .filter(|&cap| supports_sound_red || cap != CAP_SOUND_RED)
        .map(str::to_owned)
        .collect()
}

pub struct Options {
    /// Highest input extension this viewer wants to negotiate.
    pub input_mode: InputMode,
    /// `host:port`.
    pub host: String,
    /// Where this device's identity and its known hosts are kept.
    pub state: PathBuf,
    /// This device's name, shown on the host.
    pub name: String,
    /// Accept whichever host answers and remember it, if this host isn't known yet.
    pub pair: bool,
    pub display: Display,
    /// What this device decodes in hardware, most preferred first.
    pub decoders: Vec<Mode>,
    /// For tests: throw away one video datagram in this many, as a lossy network would.
    pub test_drop_one_in: Option<u32>,
    /// For tests: hold each loss report back this many milliseconds, as a slow path back to
    /// the host would.
    pub test_delay_lost_ms: Option<u32>,
    /// This app draws the cursor itself: the host leaves it out of the picture and reports its
    /// shape and position through [`Handler::cursor_shape`] and [`Handler::cursor_at`].
    pub cursor: bool,
    /// The password of the host's user, to unlock a locked host with: given on a second
    /// try, after the first failed with "the host refused: locked: ...".
    pub unlock: Option<String>,
    /// Only into a session that is already running on the host: never its login screen.
    pub attach_only: bool,
    /// Optional blind WAN relay (`remoteman-relay`) for automatic LAN-first + relay fallback.
    pub wan_relay: Option<WanRelay>,
    /// Optional expected host SHA-256 fingerprint for WAN pairing (persisted when `pair` is true).
    pub expect_fingerprint: Option<String>,
}

/// What one connection is given instead of what [`Options::state`] keeps
/// ([`Client::connect_given`]), for a program that holds the keys itself and starts a viewer
/// with them.
#[derive(Clone, Default)]
pub struct Given {
    /// This device's certificate and its key (PKCS #8), both DER, instead of the identity kept
    /// in `state/client`, which is then neither read nor made nor changed.
    pub identity: Option<(Vec<u8>, Vec<u8>)>,
    /// The host's fingerprint (the SHA-256 of its certificate, in hex): only the host with
    /// exactly that certificate is accepted, whatever `state/client/hosts` keeps for the address
    /// or [`Options::pair`] says, and nothing is written there.
    pub expect: Option<String>,
}

/// Checks a certificate and key (DER, as [`Given::identity`] takes them) belong together, and
/// gives the certificate's fingerprint.
pub fn check_identity(cert: &[u8], key: &[u8]) -> Result<String> {
    Ok(Identity::from_der(cert.to_vec(), key.to_vec())?.fingerprint)
}

/// The host's cursor image: premultiplied RGBA, rows top to bottom. Zero size: no cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorShape {
    pub width: u32,
    pub height: u32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub rgba: Vec<u8>,
}

/// What the video datagrams carry, from the host's `stream` message.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    pub epoch: u16,
    pub mode: Mode,
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    /// `bt709` or `bt2020-pq`.
    pub colour: String,
    /// With `bt2020-pq`: where SDR white sits in the signal and the brightest the host's
    /// display may go, in nits.
    pub sdr_white: u32,
    pub peak: u32,
}

/// Decoupled callback sink for incoming sound packets (`(packet, raw_flags)`).
pub type SoundSink = Box<dyn FnMut(&Packet, u8) + Send>;

/// Decoupled callback sink for incoming blob events.
pub type BlobSink = Box<dyn FnMut(&BlobEvent) + Send>;

type RumbleCallback = Arc<std::sync::Mutex<Option<Box<dyn FnMut(u8, u8, u8) + Send>>>>;

/// The app's side. Calls come from the core's own threads, one at a time.
pub trait Handler: Send + 'static {
    /// The stream is (re)starting with this format: set the decoder up afresh.
    fn stream(&mut self, info: &StreamInfo);
    /// One whole frame, in order. After a loss, frames are held back until a keyframe, so every
    /// frame handed over is decodable. `age_us` is how long ago the host captured it, once the
    /// clocks have been compared.
    fn frame(&mut self, frame: &Frame, age_us: Option<i64>);
    /// A primary frame with host timestamps if they arrived in time. `sync_rtt_us` is the
    /// round trip of the clock sample used for `age_us`, even when `timing` is absent.
    fn frame_with_timing(&mut self, frame: &Frame, age_us: Option<i64>, _timing: Option<&FrameTiming>, _sync_rtt_us: Option<u64>) {
        self.frame(frame, age_us);
    }
    /// The host's cursor changed shape (only with [`Options::cursor`]).
    fn cursor_shape(&mut self, _shape: &CursorShape) {}
    /// Where the host's cursor is, as fractions of the display; `visible` false when it has
    /// left this display. The host reports every move, the app's own included, so an app that
    /// draws the cursor at its own pointer uses this only when it hasn't moved it itself.
    fn cursor_at(&mut self, _x: f32, _y: f32, _visible: bool) {}
    /// Host position and the last relative motion processed when it was sampled.
    fn cursor_at_motion(&mut self, x: f32, y: f32, visible: bool, _motion: Option<u64>) {
        self.cursor_at(x, y, visible);
    }
    /// One of the feature messages from the host (`sound_format`, `camera_keyframe`, `status`,
    /// `file_result`, ...): see docs/PROTOCOL.md, "Features".
    fn message(&mut self, _message: &Message) {}
    /// One packet of the desktop's sound, as it arrives (after [`Client::send_message`] with
    /// `Message::Sound { on: true }`). Gaps in `seq` are packets that were lost; the app
    /// conceals them and keeps a small playout buffer.
    fn sound(&mut self, _packet: &Packet) {}
    /// Whether this handler natively decodes RFC-2198 RED audio packets (`media::FLAG_RED`)
    /// via [`Self::sound_with_flags`]. Defaults to `false` so non-RED viewers never negotiate
    /// `CAP_SOUND_RED` or receive raw RED-framed payloads.
    fn supports_sound_red(&self) -> bool {
        false
    }
    /// One packet of the desktop's sound together with its raw wire header flags byte
    /// (bit 0 = [`media::FLAG_START`], bit 1 = [`media::FLAG_RED`]). If `FLAG_RED` is set,
    /// unpacks the primary Opus payload before forwarding to [`Self::sound`] as belt-and-suspenders
    /// safety for non-RED handlers.
    fn sound_with_flags(&mut self, packet: &Packet, flags: u8) {
        if flags & media::FLAG_RED != 0 {
            if let Some((_, curr)) = Packet::unpack_red(&packet.data) {
                let clean = Packet {
                    kind: packet.kind,
                    start: packet.start,
                    seq: packet.seq,
                    time_us: packet.time_us,
                    data: curr.to_vec(),
                };
                self.sound(&clean);
            }
            return;
        }
        self.sound(packet);
    }
    /// Optional decoupled sink for incoming sound packets, driven on a dedicated bounded worker
    /// so audio queuing/decoding never blocks the video receive loop. Joined before [`Self::closed`].
    fn take_sound_sink(&mut self) -> Option<SoundSink> {
        None
    }
    /// Controller vibration feedback (large/small motor 0–255) from the host for `pad` (0–3).
    fn rumble(&mut self, _pad: u8, _large: u8, _small: u8) {}
    /// A blob from the host (what was copied there, a file): opened, its content, closed.
    fn blob(&mut self, _event: &BlobEvent) {}
    /// Optional decoupled sink for incoming blob events, driven on a dedicated blocking worker
    /// so disk/clipboard I/O never stalls video datagram reassembly. Joined before [`Self::closed`].
    fn take_blob_sink(&mut self) -> Option<BlobSink> {
        None
    }
    /// How far connecting has got. Called on the connecting thread, before
    /// [`Client::connect`] returns; after [`Stage::Display`] come `stream` and the first `frame`.
    /// The second display's picture starts (or starts afresh) as this, after this client asked
    /// for one with `Message::Display`. Its frames come to [`Handler::frame2`].
    fn stream2(&mut self, _info: &StreamInfo) {}
    /// One whole frame of the second display, in order; the first after `stream2` is a
    /// keyframe.
    fn frame2(&mut self, _frame: &Frame, _age_us: Option<i64>) {}
    fn stage(&mut self, _stage: Stage) {}
    /// This device is new to the host, whose owner now has `seconds` to confirm it there.
    /// `code` is what both sides show for comparing. Called on the connecting thread, in the
    /// middle of [`Client::connect`], which goes on waiting.
    fn pairing(&mut self, _code: &str, _seconds: u32) {}
    /// The connection is over.
    fn closed(&mut self, reason: &str);
}

/// The steps of connecting, in order, for a connecting screen. Each is reported as it begins;
/// if connecting fails, the last one reported is the one that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    /// Looking the host's name up.
    Lookup = 0,
    /// Reaching the host and checking each other's identity (this is where pairing happens).
    Handshake = 1,
    /// Saying hello: names, protocol, what the host can do.
    Hello = 2,
    /// The host is making this device's display and starting the picture.
    Display = 3,
}

fn known_host(state: &std::path::Path, host: &str) -> PathBuf {
    let mut name: String = host
        .chars()
        .map(|c| if matches!(c, ':' | '/' | '\\' | '\0') { '_' } else { c })
        .collect();
    while name.contains("..") {
        name = name.replace("..", "__");
    }
    if name.starts_with('.') {
        name.replace_range(..1, "_");
    }
    if name.is_empty() {
        name = "_".into();
    }
    state.join("client/hosts").join(name)
}

/// Forget a host this device paired with ("address:port", as it was given to
/// [`Client::connect`]): its key is thrown away, so connecting again needs pairing again.
/// Says whether it was known. The host still trusts this device until it is revoked there.
pub fn forget_host(state: &std::path::Path, host: &str) -> Result<bool> {
    match std::fs::remove_file(known_host(state, host)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("forget {host}")),
    }
}

/// Whether this device has paired with `host` ("address:port").
pub fn knows_host(state: &std::path::Path, host: &str) -> bool {
    known_host(state, host).exists()
}

/// The confirmed 64-character lowercase hex certificate fingerprint for `host`, if stored.
pub fn host_pin(state: &std::path::Path, host: &str) -> Option<String> {
    let value = std::fs::read_to_string(known_host(state, host)).ok()?;
    parse_fingerprint(&value).ok()?;
    Some(value.trim().to_ascii_lowercase())
}

/// Move a paired host's pinned key from `old` to `new` ("address:port").
/// Returns `Ok(true)` if moved (or if `old` and `new` map to the same existing pin),
/// `Ok(false)` if `old` wasn't known.
pub fn rename_host(state: &std::path::Path, old: &str, new: &str) -> Result<bool> {
    let from = known_host(state, old);
    let to = known_host(state, new);
    if from == to {
        return Ok(from.exists());
    }
    if !from.exists() {
        return Ok(false);
    }
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::rename(&from, &to) {
        Ok(()) => Ok(true),
        Err(e)
            if matches!(e.kind(), std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied)
                && to.exists()
                && !from.to_string_lossy().eq_ignore_ascii_case(&to.to_string_lossy()) =>
        {
            std::fs::remove_file(&to).with_context(|| format!("replace {new}"))?;
            std::fs::rename(&from, &to).with_context(|| format!("rename {old} to {new}"))?;
            Ok(true)
        }
        Err(e) => Err(e).with_context(|| format!("rename {old} to {new}")),
    }
}

/// Store a validated 64-character hex certificate fingerprint for `host` ("address:port"),
/// replacing any existing pin atomically.
pub fn pin_host(state: &std::path::Path, host: &str, fingerprint: &str) -> Result<()> {
    use std::io::Write;
    parse_fingerprint(fingerprint)?;
    let fp = fingerprint.trim().to_ascii_lowercase();
    let known = known_host(state, host);
    let dir = known.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let mut pin = tempfile::NamedTempFile::new_in(dir)?;
    pin.write_all(fp.as_bytes())?;
    pin.persist(&known).map_err(|e| e.error)?;
    Ok(())
}

enum FromHost {
    Stream(StreamInfo),
    /// The second display's picture starts (afresh).
    Stream2(StreamInfo),
    Cursor(CursorShape),
    Message(Message),
}

/// Timing can precede the stream description or outlive a lost frame. Keep it separate
/// from the video queues so it cannot displace fragments or hold up a picture.
#[derive(Default)]
struct PendingTimings(std::collections::VecDeque<FrameTiming>);

impl PendingTimings {
    const LIMIT: usize = 64;

    fn receive(&mut self, datagram: &[u8]) {
        let Ok(timing) = FrameTiming::parse(datagram) else { return };
        if self.0.len() == Self::LIMIT {
            self.0.pop_front();
        }
        self.0.push_back(timing);
    }

    fn take(&mut self, frame: &Frame) -> Option<FrameTiming> {
        let index = self.0.iter().rposition(|t| {
            t.epoch == frame.epoch && t.number == frame.number && t.capture_us == frame.capture_us
        })?;
        self.0.remove(index)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    /// Frames that never arrived whole.
    pub lost: u32,
    /// Times the host was told of a loss (or asked for a keyframe).
    pub keyframe_requests: u32,
    /// The shortest round trip seen, in microseconds (0: none yet).
    pub round_trip_us: u32,
    /// Fragments rebuilt from the host's parity datagrams: each would have cost a frame.
    pub repaired: u32,
}

/// Extended WAN transport, reassembly, RTT percentile, and freeze telemetry.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WanStats {
    pub repaired: u64,
    pub reorder_saved: u64,
    pub reorder_evicted: u64,
    pub ooo_packets: u64,
    pub last_fragment_spread_us: u64,
    pub max_datagram_size: u32,
    pub rtt_min_us: u64,
    pub rtt_p50_us: u64,
    pub rtt_p95_us: u64,
    pub rtt_jitter_us: u64,
    pub freeze_ms_total: u64,
    pub freeze_ms_max: u64,
    pub estimated_bps: u64,
    pub queuing_delay_us: u64,
    pub ecn_ce_events: u64,
    pub nack_sent: u64,
    pub nack_repaired: u64,
}

#[derive(Default)]
struct Counters {
    lost: AtomicU32,
    requests: AtomicU32,
    rtt: AtomicU32,
    last_pong: std::sync::Mutex<Option<(Instant, u32)>>,
    repaired: AtomicU64,
    reorder_saved: AtomicU64,
    reorder_evicted: AtomicU64,
    ooo_packets: AtomicU64,
    last_fragment_spread_us: AtomicU64,
    rtt_min_us: AtomicU64,
    rtt_p50_us: AtomicU64,
    rtt_p95_us: AtomicU64,
    rtt_jitter_us: AtomicU64,
    freeze_ms_total: AtomicU64,
    freeze_ms_max: AtomicU64,
    nack_sent: AtomicU64,
    nack_repaired: AtomicU64,
}

impl Counters {
    fn rtt_min_us(&self) -> u64 {
        self.rtt_min_us.load(Ordering::Relaxed)
    }

    fn latest_pong_us(&self) -> Option<u32> {
        let (at, us) = (*self.last_pong.lock().unwrap())?;
        (at.elapsed() < Duration::from_secs(3)).then_some(us)
    }

    fn latest_or_min_rtt_us(&self, conn: &Connection) -> u64 {
        if let Some(us) = self.latest_pong_us() {
            us as u64
        } else {
            let min = self.rtt_min_us();
            if min > 0 { min } else { conn.rtt().as_micros() as u64 }
        }
    }

    fn record_freeze(&self, since: Instant) {
        let ms = since.elapsed().as_millis().min(u64::MAX as u128) as u64;
        if ms > 0 {
            self.freeze_ms_total.fetch_add(ms, Ordering::Relaxed);
            self.freeze_ms_max.fetch_max(ms, Ordering::Relaxed);
        }
    }
}

/// Reorder grace window derived from observed minimum RTT:
/// 0 ms on LAN (`min_rtt_us < 5_000`), otherwise `min(5 ms, (rtt_ms / 4).max(2))` on WAN.
pub(crate) fn reorder_grace_for_rtt_us(min_rtt_us: u64) -> Duration {
    if min_rtt_us < 5_000 {
        Duration::ZERO
    } else {
        let rtt_ms = min_rtt_us / 1_000;
        Duration::from_millis((rtt_ms / 4).clamp(2, 5))
    }
}

/// Retry interval for repeated `Lost` / `Keyframe` reports, scaled to RTT.
pub(crate) fn lost_retry_interval(latest_rtt_us: u64) -> Duration {
    let latest_rtt_ms = latest_rtt_us / 1_000;
    Duration::from_millis(40u64.max((latest_rtt_ms.saturating_mul(3) / 2).min(250)))
}

/// Whether the current path RTT is low enough for 1-RTT surgical fragment NACK repair
/// without delaying fallback LTR recovery (loopback / LAN and low-RTT WAN up to 26 ms min / 34 ms latest).
pub(crate) fn nack_eligible_for_rtt(min_rtt_us: u64, latest_rtt_us: u64) -> bool {
    min_rtt_us <= 26_000 && latest_rtt_us <= 34_000
}

/// Bounded reorder grace window applied ONLY while an in-flight NACK is awaiting its resent
/// fragment(s), tightly capped at 20 ms so a failed NACK never adds multi-frame stall.
pub(crate) fn nack_grace_for_rtt_us(rtt_us: u64) -> Duration {
    let rtt_ms = rtt_us / 1_000;
    Duration::from_millis((rtt_ms + 4).clamp(6, 20))
}

/// Sends microphone packets on a client's connection, from any thread: as
/// [`Client::send_mic`]. Sending after the client has closed does nothing.
#[derive(Clone)]
pub struct MicSender(Connection);

impl MicSender {
    pub fn send(&self, start: bool, seq: u32, time_us: u64, data: &[u8]) {
        let packet = Packet { kind: media::KIND_MIC, start, seq, time_us, data: data.to_vec() };
        let _ = self.0.send_datagram(packet.write().into());
    }
}

struct PendingCameraFrame {
    epoch: u16,
    number: u32,
    key: bool,
    time_us: u64,
    data: Vec<u8>,
    generation: u64,
}

struct CameraPacer {
    conn: Connection,
    safe_max_payload: usize,
    /// `(epoch, next_frame_number)`.
    seq: std::sync::Mutex<(u16, u32)>,
    pending: std::sync::Mutex<Option<PendingCameraFrame>>,
    generation: AtomicU64,
    notify: tokio::sync::Notify,
}

impl CameraPacer {
    fn new(conn: Connection, safe_max_payload: usize) -> Arc<Self> {
        let pacer = Arc::new(Self {
            conn,
            safe_max_payload,
            seq: std::sync::Mutex::new((0, 0)),
            pending: std::sync::Mutex::new(None),
            generation: AtomicU64::new(0),
            notify: tokio::sync::Notify::new(),
        });
        let worker = Arc::clone(&pacer);
        tokio::spawn(async move {
            worker.run().await;
        });
        pacer
    }

    fn reset_epoch(&self, bump_epoch: bool) {
        if bump_epoch {
            let mut seq = self.seq.lock().unwrap();
            *seq = (seq.0.wrapping_add(1), 0);
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.pending.lock().unwrap().take();
        self.notify.notify_one();
    }

    fn enqueue(&self, data: &[u8], key: bool, time_us: u64) {
        if self.conn.close_reason().is_some() || self.conn.max_datagram_size().is_none() {
            return;
        }
        let (epoch, number) = {
            let mut seq = self.seq.lock().unwrap();
            let now = *seq;
            seq.1 = seq.1.wrapping_add(1);
            now
        };
        let generation = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        *self.pending.lock().unwrap() = Some(PendingCameraFrame {
            epoch,
            number,
            key,
            time_us,
            data: data.to_vec(),
            generation,
        });
        self.notify.notify_one();
    }

    fn take_pending(&self) -> Option<PendingCameraFrame> {
        self.pending.lock().unwrap().take()
    }

    async fn run(self: Arc<Self>) {
        loop {
            while let Some(frame) = self.take_pending() {
                if self.conn.close_reason().is_some() {
                    return;
                }
                let Some(max) = self.conn.max_datagram_size() else {
                    continue;
                };
                let max = max.min(self.safe_max_payload).max(remoteman_proto::video::HEADER + 1);
                let mut frags = remoteman_proto::video::fragment_as(
                    media::KIND_CAMERA,
                    &frame.data,
                    frame.key,
                    false,
                    frame.epoch,
                    frame.number,
                    frame.time_us,
                    max,
                );
                let pace_wan = self.conn.rtt() >= Duration::from_millis(5) && frags.len() > 3;
                if !pace_wan {
                    for d in frags {
                        if self.generation.load(Ordering::Acquire) != frame.generation {
                            break;
                        }
                        if self.conn.send_datagram(d.into()).is_err() {
                            break;
                        }
                    }
                    continue;
                }
                // Spread multi-fragment WAN camera frames over ~10 ms in 2–3 packet micro-batches
                // so a 40 KB camera I-frame never bursts ahead of interactive input datagrams.
                let batch_size = if frags.len() > 40 { 3 } else { 2 };
                let batches = frags.len().div_ceil(batch_size);
                let step = Duration::from_millis(10) / (batches.saturating_sub(1).max(1) as u32);
                let start = tokio::time::Instant::now();
                for (idx, chunk) in frags.chunks_mut(batch_size).enumerate() {
                    if self.generation.load(Ordering::Acquire) != frame.generation {
                        break;
                    }
                    if idx > 0 {
                        let target = start + step * (idx as u32);
                        let aborted = tokio::select! {
                            biased;
                            _ = self.conn.closed() => return,
                            _ = self.notify.notified() => {
                                self.generation.load(Ordering::Acquire) != frame.generation
                            }
                            _ = tokio::time::sleep_until(target) => {
                                self.generation.load(Ordering::Acquire) != frame.generation
                            }
                        };
                        if aborted {
                            break;
                        }
                    }
                    for d in chunk {
                        if self.generation.load(Ordering::Acquire) != frame.generation {
                            break;
                        }
                        if self.conn.send_datagram(std::mem::take(d).into()).is_err() {
                            break;
                        }
                    }
                }
            }
            tokio::select! {
                biased;
                _ = self.conn.closed() => return,
                _ = self.notify.notified() => {}
            }
        }
    }
}

/// Sends camera frames on a client's connection, from any thread: as [`Client::send_camera`].
/// Sending after the client has closed does nothing.
#[derive(Clone)]
pub struct CameraSender(Arc<CameraPacer>);

impl CameraSender {
    pub fn send(&self, data: &[u8], key: bool, time_us: u64) {
        self.0.enqueue(data, key, time_us);
    }
}

/// Why a host closed the connection: the codes of docs/PROTOCOL.md, "Connection".
pub const CLOSE_DROPPED: u32 = 2;
pub const CLOSE_REVOKED: u32 = 3;

/// Client-side state for low-latency QUIC input datagrams (`media::KIND_INPUT`).
#[derive(Default)]
struct InputDatagramSender {
    preview: input_preview::Sender,
    display: u8,
    display_synced: bool,
    pointer_seq: [u32; 2],
    cum_dx_q8: [i64; 2],
    cum_dy_q8: [i64; 2],
    pad_seq: [u32; 4],
    /// Last `(flags, buttons)` sent per pad (with transport-only `FLAG_BUTTON_EDGE` cleared).
    pad_discrete: [Option<(u8, u16)>; 4],
}

impl InputDatagramSender {
    /// Returns `true` when `Event::Display(d)` should actually be sent on the wire, updating the
    /// tracked display state; returns `false` when redundant (already targeting `d`).
    fn should_send_display(&mut self, d: u8) -> bool {
        if self.display == d && (self.display_synced || d == 0) {
            self.display_synced = true;
            return false;
        }
        self.display = d;
        self.display_synced = true;
        true
    }

    fn reset_display_target(&mut self) {
        self.display = 0;
        self.display_synced = false;
    }

    /// Build the next cumulative `PointerBy` datagram for the active display.
    /// Returns `Ok(Some(dg))` when a non-zero quantized delta is ready, `Ok(None)` when the delta
    /// quantized to zero (nothing to send), or `Err(())` when the display index is out of range.
    fn next_pointer_by_datagram(&mut self, dx: f32, dy: f32) -> Result<Option<media::InputDatagram>, ()> {
        let idx = self.display as usize;
        if idx >= self.pointer_seq.len() {
            return Err(());
        }
        let dx_q8 = (dx as f64 * 256.0).round() as i64;
        let dy_q8 = (dy as f64 * 256.0).round() as i64;
        if dx_q8 == 0 && dy_q8 == 0 {
            return Ok(None);
        }
        self.cum_dx_q8[idx] = self.cum_dx_q8[idx].wrapping_add(dx_q8);
        self.cum_dy_q8[idx] = self.cum_dy_q8[idx].wrapping_add(dy_q8);
        self.pointer_seq[idx] = self.pointer_seq[idx].wrapping_add(1);
        Ok(Some(media::InputDatagram::PointerBy {
            display: self.display,
            seq: self.pointer_seq[idx],
            cum_dx_q8: self.cum_dx_q8[idx],
            cum_dy_q8: self.cum_dy_q8[idx],
        }))
    }
}

pub struct Client {
    runtime: Option<tokio::runtime::Runtime>,
    /// For starting work from any thread, the core's own callbacks included.
    tasks: tokio::runtime::Handle,
    control: tokio::sync::mpsc::Sender<Message>,
    /// Paced camera sender (drops stale frames on WAN).
    camera: Arc<CameraPacer>,
    conn: Connection,
    _endpoint: Endpoint,
    magic: Option<Arc<MagicSocket>>,
    host_fp_bytes: Option<[u8; 32]>,
    telemetry: Arc<TransportTelemetry>,
    input: tokio::sync::mpsc::UnboundedSender<Event>,
    input_dgram: Arc<std::sync::Mutex<InputDatagramSender>>,
    preview_enabled: bool,
    motion_feedback: bool,
    absolute_preview: bool,
    combined_buttons: bool,
    input_origin: Instant,
    input_sync: tokio::sync::watch::Receiver<Option<(i64, u64)>>,
    click_feedback: bool,
    counters: Arc<Counters>,
    /// The host's name and operating system, from its hello.
    pub host_name: String,
    pub host_os: String,
    pub host_features: Vec<String>,
    /// The host's certificate fingerprint.
    pub host_fingerprint: String,
    /// The host wants a code from an authenticator app before it starts the session.
    pub host_second_factor: bool,
    second_factor: Arc<std::sync::Mutex<Ask>>,
    rumble_cb: RumbleCallback,
}

/// Who is told the host wants a code, and what is waiting for someone to tell.
struct Ask {
    callback: Option<Box<dyn FnMut(Option<u32>) + Send>>,
    /// The host asked (`Some(None)`) or said "wrong" (`Some(Some(left))`) before a callback was set.
    pending: Option<Option<u32>>,
}

impl Ask {
    fn fire(ask: &std::sync::Mutex<Ask>, left: Option<u32>) {
        let mut ask = ask.lock().unwrap();
        match ask.callback.as_mut() {
            Some(f) => f(left),
            None => ask.pending = Some(left),
        }
    }
}

struct VideoIo<'a> {
    clock_rx: &'a tokio::sync::watch::Receiver<Option<(i64, u64)>>,
    ctl_tx: &'a tokio::sync::mpsc::Sender<Message>,
    video: &'a Connection,
    counters: &'a Counters,
}

struct VideoReceiveState {
    r: Reassembler,
    timings: PendingTimings,
    started: bool,
    need_key: bool,
    missed: Option<u32>,
    asked: Option<Instant>,
    freeze_start: Option<Instant>,
    lost_seq: u32,
    last_feedback_at: Instant,
    fb_frames: u32,
    fb_prev_repaired: u64,
    fb_prev_lost: u64,
    fb_prev_reorder_saved: u64,
    host_has_lost_dgram: bool,
    host_has_wan_feedback: bool,
    host_has_frag_nack: bool,
    last_delivered_or_lost: Option<u32>,
    partial_frames: std::collections::BTreeSet<u32>,
    nacked_frames: std::collections::BTreeMap<u32, Instant>,
    nack_poll_at: Option<Instant>,
    o_delay: Option<u32>,
}

impl VideoReceiveState {
    fn sync_stats(&self, c: &Counters) {
        let s = self.r.stats();
        c.repaired.store(s.repaired, Ordering::Relaxed);
        c.reorder_saved.store(s.reorder_saved, Ordering::Relaxed);
        c.reorder_evicted.store(s.reorder_evicted, Ordering::Relaxed);
        c.ooo_packets.store(s.ooo_packets, Ordering::Relaxed);
        c.last_fragment_spread_us.store(s.last_fragment_spread_us, Ordering::Relaxed);
        c.nack_sent.store(s.nack_sent, Ordering::Relaxed);
        c.nack_repaired.store(s.nack_repaired, Ordering::Relaxed);
    }

    fn effective_min_rtt_us(video: &Connection, c: &Counters) -> u64 {
        let min = c.rtt_min_us();
        if min > 0 { min } else { video.rtt().as_micros() as u64 }
    }

    fn update_reorder_grace(&mut self, now: Instant, video: &Connection, c: &Counters) {
        let min_rtt_us = Self::effective_min_rtt_us(video, c);
        let latest_rtt_us = c.latest_or_min_rtt_us(video);
        let max_nack_age = nack_grace_for_rtt_us(latest_rtt_us) + Duration::from_millis(10);
        self.nacked_frames
            .retain(|_, sent_at| now.saturating_duration_since(*sent_at) <= max_nack_age);
        let base = reorder_grace_for_rtt_us(c.rtt_min_us());
        let grace = if self.host_has_frag_nack
            && !self.nacked_frames.is_empty()
            && nack_eligible_for_rtt(min_rtt_us, latest_rtt_us)
        {
            base.max(nack_grace_for_rtt_us(latest_rtt_us))
        } else {
            base
        };
        if self.r.reorder_grace() != grace {
            self.r.set_reorder_grace(grace);
        }
    }

    fn note_incoming_partial(&mut self, d: &[u8]) {
        let epoch = self.r.epoch();
        let candidate = match d.first() {
            Some(&KIND_VIDEO) => Fragment::parse(d)
                .ok()
                .filter(|(f, _)| f.epoch == epoch && f.count > 1)
                .map(|(f, _)| f.frame),
            Some(&KIND_PARITY) => Parity::parse(d)
                .ok()
                .filter(|(p, _)| p.epoch == epoch && p.count > 1)
                .map(|(p, _)| p.frame),
            Some(&KIND_PARITY_INTERLEAVED) => InterleavedParity::parse(d)
                .ok()
                .filter(|(p, _)| p.epoch == epoch && p.frag_count > 1)
                .map(|(p, _)| p.frame),
            _ => None,
        };
        if let Some(frame) = candidate
            && self.last_delivered_or_lost.is_none_or(|n| frame > n)
        {
            self.partial_frames.insert(frame);
        }
    }

    fn collect_and_schedule_nacks(
        &mut self,
        now: Instant,
        from_timer: bool,
    ) -> Vec<media::NackDatagram> {
        let nacks = self.r.collect_nacks(now, Duration::from_millis(2), 6);
        for nack in &nacks {
            self.nacked_frames.entry(nack.frame).or_insert(now);
        }
        if self.partial_frames.is_empty() {
            self.nack_poll_at = None;
        } else if from_timer {
            self.nack_poll_at = if !nacks.is_empty() {
                Some(now + Duration::from_millis(3))
            } else {
                None
            };
        } else {
            let next = now + Duration::from_millis(3);
            self.nack_poll_at = Some(self.nack_poll_at.map_or(next, |cur| cur.min(next)));
        }
        nacks
    }

    fn poll_nacks(&mut self, now: Instant, io: &VideoIo<'_>, from_timer: bool) {
        if !self.host_has_frag_nack || !self.started {
            self.nack_poll_at = None;
            self.nacked_frames.clear();
            return;
        }
        let min_rtt_us = Self::effective_min_rtt_us(io.video, io.counters);
        let latest_rtt_us = io.counters.latest_or_min_rtt_us(io.video);
        if !nack_eligible_for_rtt(min_rtt_us, latest_rtt_us) {
            self.nack_poll_at = None;
            self.nacked_frames.clear();
            self.update_reorder_grace(now, io.video, io.counters);
            return;
        }
        let nacks = self.collect_and_schedule_nacks(now, from_timer);
        if !nacks.is_empty() {
            for nack in &nacks {
                let _ = io.video.send_datagram(nack.write().to_vec().into());
            }
            self.update_reorder_grace(now, io.video, io.counters);
            self.sync_stats(io.counters);
        }
    }

    fn report_loss(&mut self, last_frame: u32, io: &VideoIo<'_>) {
        let latest_rtt_us = io.counters.latest_or_min_rtt_us(io.video);
        let retry = lost_retry_interval(latest_rtt_us);
        if self.asked.is_some_and(|t| t.elapsed() <= retry) {
            return;
        }
        let (m, lost_dg) = match self.missed {
            Some(first) if !self.need_key => {
                let first = first.min(last_frame);
                let dg = self.host_has_lost_dgram.then(|| {
                    self.lost_seq = self.lost_seq.wrapping_add(1);
                    media::LostDatagram {
                        epoch: self.r.epoch(),
                        first,
                        last: last_frame,
                        seq: self.lost_seq,
                    }
                    .write()
                });
                (Message::Lost { first, last: last_frame, epoch: Some(self.r.epoch()) }, dg)
            }
            _ => (Message::Keyframe, None),
        };
        let wan_dup = latest_rtt_us >= 10_000;
        let sent = match self.o_delay {
            Some(ms) => {
                let late = io.ctl_tx.clone();
                let late_conn = io.video.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(ms as u64)).await;
                    if let Some(dg) = lost_dg
                        && late_conn.send_datagram(dg.to_vec().into()).is_ok()
                    {
                        if wan_dup {
                            tokio::time::sleep(Duration::from_millis(4)).await;
                            let _ = late_conn.send_datagram(dg.to_vec().into());
                        }
                        return;
                    }
                    let _ = late.send(m).await;
                });
                true
            }
            None => {
                let dg_sent = if let Some(dg) = lost_dg {
                    let ok = io.video.send_datagram(dg.to_vec().into()).is_ok();
                    if ok && wan_dup {
                        let dup_conn = io.video.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(4)).await;
                            let _ = dup_conn.send_datagram(dg.to_vec().into());
                        });
                    }
                    ok
                } else {
                    false
                };
                if dg_sent {
                    true
                } else {
                    io.ctl_tx.try_send(m).is_ok()
                }
            }
        };
        if sent {
            io.counters.requests.fetch_add(1, Ordering::Relaxed);
            self.asked = Some(Instant::now());
        }
    }

    fn maybe_send_feedback(&mut self, video: &Connection, c: &Counters, timer_fired: bool) {
        if !self.host_has_wan_feedback || !self.started {
            return;
        }
        let rtt_us = c.latest_or_min_rtt_us(video);
        if rtt_us < 5_000 {
            return;
        }
        let due = if timer_fired {
            self.last_feedback_at.elapsed() >= Duration::from_millis(180)
        } else {
            self.fb_frames >= 15 || self.last_feedback_at.elapsed() >= Duration::from_millis(200)
        };
        if !due {
            return;
        }
        let s = self.r.stats();
        let cur_lost = c.lost.load(Ordering::Relaxed) as u64;
        let fb = media::FeedbackDatagram {
            repaired_delta: s.repaired.saturating_sub(self.fb_prev_repaired).min(u32::MAX as u64) as u32,
            lost_delta: cur_lost.saturating_sub(self.fb_prev_lost).min(u32::MAX as u64) as u32,
            reorder_saved_delta: s.reorder_saved.saturating_sub(self.fb_prev_reorder_saved).min(u32::MAX as u64) as u32,
            owd_jitter_us: c.rtt_jitter_us.load(Ordering::Relaxed).min(u32::MAX as u64) as u32,
        };
        self.fb_prev_repaired = s.repaired;
        self.fb_prev_lost = cur_lost;
        self.fb_prev_reorder_saved = s.reorder_saved;
        self.fb_frames = 0;
        self.last_feedback_at = Instant::now();
        let _ = video.send_datagram(fb.write().to_vec().into());
    }

    fn handle_outcome(
        &mut self,
        outcome: PushOutcome,
        handler: &mut dyn Handler,
        now_us: &impl Fn() -> u64,
        io: &VideoIo<'_>,
    ) {
        self.sync_stats(io.counters);
        let newly_lost = self.r.take_lost().or(outcome.missed);
        if let Some((first, last)) = newly_lost {
            self.last_delivered_or_lost =
                Some(self.last_delivered_or_lost.map_or(last, |p| p.max(last)));
            self.partial_frames.retain(|&n| n > last);
            self.nacked_frames.retain(|&n, _| n > last);
            io.counters.lost.fetch_add(last - first + 1, Ordering::Relaxed);
            // Keep the earliest loss not yet recovered from.
            self.missed = Some(self.missed.map_or(first, |m| m.min(first)));
            self.asked = None;
            self.freeze_start.get_or_insert_with(Instant::now);
            if outcome.frames.is_empty() {
                self.report_loss(last, io);
            }
        }
        for frame in outcome.frames {
            self.last_delivered_or_lost =
                Some(self.last_delivered_or_lost.map_or(frame.number, |p| p.max(frame.number)));
            self.partial_frames.retain(|&n| n > frame.number);
            self.nacked_frames.retain(|&n, _| n > frame.number);
            let usable = frame.key || (frame.recovery && !self.need_key);
            if (self.need_key || self.missed.is_some()) && !usable {
                self.freeze_start.get_or_insert_with(Instant::now);
                self.report_loss(frame.number, io);
                continue;
            }
            if let Some(since) = self.freeze_start.take() {
                io.counters.record_freeze(since);
            }
            self.need_key = false;
            self.missed = None;
            let sample = *io.clock_rx.borrow();
            let age = sample.map(|(offset, _)| now_us() as i64 + offset - frame.capture_us as i64);
            let timing = self.timings.take(&frame);
            handler.frame_with_timing(&frame, age, timing.as_ref(), sample.map(|(_, rtt)| rtt));
            self.fb_frames += 1;
            self.maybe_send_feedback(io.video, io.counters, false);
        }
        if self.partial_frames.is_empty() {
            self.nack_poll_at = None;
        }
        self.update_reorder_grace(Instant::now(), io.video, io.counters);
    }
}

impl Client {
    /// Connect and say hello. Returns once the host has answered; `handler` then gets the stream.
    pub fn connect(options: Options, handler: impl Handler) -> Result<Self> {
        Self::connect_given(options, Given::default(), handler)
    }

    /// As [`Client::connect`], with this device's identity or the host's fingerprint (or both)
    /// given for this connection rather than taken from `options.state` ([`Given`]).
    pub fn connect_given(options: Options, given: Given, handler: impl Handler) -> Result<Self> {
        Self::connect_until(options, given, handler, std::future::pending())
    }

    fn connect_until(options: Options, given: Given, handler: impl Handler, cancelled: impl std::future::Future<Output = ()>) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("remoteman").enable_all().build()?;
        let mut this = runtime.block_on(async {
            tokio::select! {
                biased;
                _ = cancelled => anyhow::bail!("connection cancelled"),
                result = Self::start(options, given, Box::new(handler)) => result,
            }
        })?;
        this.runtime = Some(runtime);
        Ok(this)
    }

    async fn start(o: Options, given: Given, mut handler: Box<dyn Handler>) -> Result<Self> {
        handler.stage(Stage::Lookup);
        let given_id_present = given.identity.is_some();
        let identity = Arc::new(match given.identity {
            Some((cert, key)) => Identity::from_der(cert, key).context("the identity given")?,
            None => Identity::load_or_create(&o.state.join("client"))?,
        });
        let known = known_host(&o.state, &o.host);
        let expected = given.expect.map(|fp| fp.trim().to_ascii_lowercase());
        let opt_expected = o.expect_fingerprint.as_deref().map(|fp| fp.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let persist_opt_pin = expected.is_none() && opt_expected.is_some() && o.pair && !given_id_present;
        let expect = match (&expected, &opt_expected, std::fs::read_to_string(&known)) {
            (Some(fp), _, _) => Expect::Fingerprint(fp.clone()),
            (None, Some(fp), _) => Expect::Fingerprint(fp.clone()),
            (None, None, Ok(fp)) => Expect::Fingerprint(fp.trim().to_owned()),
            (None, None, Err(e)) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            (None, None, Err(_)) if o.pair && o.unlock.as_deref().unwrap_or("").is_empty() => Expect::Anyone,
            (None, None, Err(_)) => bail!("{} isn't paired yet", o.host),
        };
        let pairing = matches!(expect, Expect::Anyone);
        let o_drop = o.test_drop_one_in.filter(|n| *n > 1);
        let o_delay = o.test_delay_lost_ms.filter(|ms| *ms > 0);
        handler.stage(Stage::Handshake);
        let telemetry = Arc::new(TransportTelemetry::new());
        let (endpoint, conn, fingerprint, magic, is_relayed) = wan_relay::connect_lan_then_relay(
            &o.host, o.wan_relay, Arc::clone(&identity), expect, Arc::clone(&telemetry),
        )
        .await
        .map_err(|e| match expected.as_ref().or(opt_expected.as_ref()) {
            Some(fp) if format!("{e:#}").contains("isn't the host that was paired") => anyhow::anyhow!("{} isn't the host that was expected: its certificate's fingerprint isn't {fp}", o.host),
            _ => e,
        })?;
        let host_fp_bytes = parse_fingerprint(&fingerprint).ok();
        let is_tailnet = !is_relayed && is_tailnet_or_vpn_ip(conn.remote_address().ip());
        let safe_max_dgram = safe_max_datagram_payload(is_relayed, is_tailnet);
        let clock = Instant::now();
        let now_us = move || clock.elapsed().as_micros() as u64;
        handler.stage(Stage::Hello);
        let (mut send, mut recv) = conn.open_bi().await?;
        let _ = send.set_priority(20);
        let input_preview = o.input_mode >= InputMode::Ordered;
        let cursor_motion = o.cursor && o.input_mode >= InputMode::Motion;
        let cursor_absolute = cursor_motion;
        let cursor_click = cursor_motion && o.input_mode == InputMode::Clicks;
        let pointer_curve = cursor_motion;
        write_message(&mut send, &Message::ClientHello { proto: remoteman_proto::PROTO, name: o.name, display: o.display, decoders: o.decoders, cursor: o.cursor, unlock: o.unlock, way_in: o.attach_only.then(|| "attach".to_owned()), parity: true, frame_timing: true, input_preview, cursor_motion, cursor_absolute, cursor_click, pointer_curve }).await?;
        let (host_name, host_os, host_features, host_second_factor) = loop {
            match read_message(&mut recv).await?.context("the host closed the connection")? {
                Message::HostHello { name, os, features, second_factor, .. } => break (name, os, features, second_factor.is_some()),
                Message::Error { code, message } => bail!("the host refused: {code}: {message}"),
                // New here, and the host's owner is being asked: show the code and wait.
                Message::Pairing { seconds } => handler.pairing(&remoteman_transport::pair_code(&fingerprint, &identity.fingerprint), seconds),
                _ => {}
            }
        };
        let offered = |name: &str| host_features.iter().any(|f| f == name);
        let preview_enabled = input_preview && offered(input_preview::FEATURE);
        let motion_feedback = preview_enabled && cursor_motion && offered(input_preview::CURSOR_MOTION);
        let absolute_preview = motion_feedback && cursor_absolute && offered(input_preview::CURSOR_ABSOLUTE);
        let combined_buttons = absolute_preview && offered(input_preview::BUTTON_AT);
        let click_feedback = motion_feedback && cursor_click && offered(input_preview::CURSOR_CLICK);
        let host_has_lost_dgram = offered(CAP_LOST_DGRAM);
        let host_has_wan_feedback = offered(CAP_WAN_FEEDBACK);
        let host_has_frag_nack = offered(CAP_FRAG_NACK);
        let host_has_any_wan_cap = CLIENT_WAN_CAPABILITIES.iter().any(|cap| offered(cap));
        let client_wan_caps = client_wan_capabilities(handler.supports_sound_red());
        // Advertise client WAN gaming capabilities via `Message::Features` only when the host
        // already announced at least one WAN capability (100% unchanged wire traffic for legacy
        // hosts; deferred until after 2FA completes if the host requires second factor).
        if host_has_any_wan_cap && !host_second_factor {
            let _ = write_message(&mut send, &Message::Features { features: client_wan_caps.clone() }).await;
        }
        // The host sends its hello after accepting this device. A cancelled pairing
        // leaves no pin, and concurrent confirmations cannot replace an existing one.
        if pairing || persist_opt_pin {
            use std::io::Write;
            let dir = known.parent().unwrap();
            std::fs::create_dir_all(dir)?;
            let mut pin = tempfile::NamedTempFile::new_in(dir)?;
            pin.write_all(fingerprint.as_bytes())?;
            if let Err(e) = pin.persist_noclobber(&known) {
                if e.error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e.error.into());
                }
                anyhow::ensure!(std::fs::read_to_string(&known)?.trim() == fingerprint, "{} isn't the host that was paired", o.host);
            }
        }
        handler.stage(Stage::Display);

        // A host that asks for a code from an authenticator app sends nothing more until it has one
        // (docs/PROTOCOL.md, "Second factor"): the app is asked through `Client::on_second_factor`.
        let ask = Arc::new(std::sync::Mutex::new(Ask { callback: None, pending: host_second_factor.then_some(None) }));
        let asks = ask.clone();
        let rumble_cb: RumbleCallback = Arc::new(std::sync::Mutex::new(None));
        let rumbles = rumble_cb.clone();
        let counters = Arc::new(Counters::default());
        let mut dgram_sender = InputDatagramSender::default();
        if host_has_wan_feedback {
            dgram_sender.preview.enable_wan_extensions();
        }
        let input_dgram = Arc::new(std::sync::Mutex::new(dgram_sender));
        let camera = CameraPacer::new(conn.clone(), safe_max_dgram);
        let (ctl_tx, mut ctl_rx) = tokio::sync::mpsc::channel::<Message>(16);
        let control = ctl_tx.clone();
        let (epoch_tx, mut epoch_rx) = tokio::sync::mpsc::unbounded_channel::<FromHost>();
        let (clock_tx, clock_rx) = tokio::sync::watch::channel(None::<(i64, u64)>);
        let input_sync = clock_rx.clone();

        // Control out: pings and keyframe requests.
        tokio::spawn(async move {
            while let Some(m) = ctl_rx.recv().await {
                if write_message(&mut send, &m).await.is_err() {
                    break;
                }
            }
        });
        let pings = ctl_tx.clone();
        tokio::spawn(async move {
            for id in 0.. {
                if pings.send(Message::Ping { id, client_us: now_us() }).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(if id < 10 { 50 } else { 1000 })).await;
            }
        });
        // Control in: stream descriptions, clock answers, errors.
        let c = counters.clone();
        let (closed_tx, mut closed_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let failed = closed_tx.clone();
        tokio::spawn(async move {
            let mut clock = clock::HostClock::new();
            while let Ok(Some(m)) = read_message(&mut recv).await {
                match m {
                    Message::Stream { epoch, mode, width, height, refresh, colour, index, sdr_white, peak } => {
                        // (What a host leaves out is the usual: 203 nits for white, 1000 at most.)
                        let info = StreamInfo { epoch, mode, width, height, refresh, colour, sdr_white: if sdr_white == 0 { 203 } else { sdr_white }, peak: if peak == 0 { 1000 } else { peak } };
                        let _ = epoch_tx.send(if index == 0 { FromHost::Stream(info) } else { FromHost::Stream2(info) });
                    }
                    Message::Cursor { width, height, hot_x, hot_y, rgba } => {
                        const MAX_CURSOR_DIM: u32 = 512;
                        let rgba = remoteman_proto::control::decode_bytes(&rgba).unwrap_or_default();
                        // An image that isn't the size it claims (or is absurdly large) is shown
                        // as no cursor. Checked arithmetic prevents 64-bit wraparound.
                        let expected = (width <= MAX_CURSOR_DIM && height <= MAX_CURSOR_DIM)
                            .then(|| (width as usize).checked_mul(height as usize)?.checked_mul(4))
                            .flatten();
                        let ok = expected == Some(rgba.len());
                        let shape = if ok { CursorShape { width, height, hot_x, hot_y, rgba } } else { CursorShape { width: 0, height: 0, hot_x: 0, hot_y: 0, rgba: Vec::new() } };
                        let _ = epoch_tx.send(FromHost::Cursor(shape));
                    }
                    Message::Pong { client_us, host_us, .. } => {
                        let back_us = now_us();
                        // Keep the latest network sample separate from the clock's minimum.
                        let elapsed = back_us.saturating_sub(client_us).min(u32::MAX as u64) as u32;
                        *c.last_pong.lock().unwrap() = Some((Instant::now(), elapsed));
                        // The shortest recent round trip gives the best clock estimate, and
                        // follows the two clocks' drift (`clock`, issue #37).
                        if let Some((offset, rtt)) = clock.pong(client_us, back_us, host_us) {
                            c.rtt.store(rtt as u32, Ordering::Relaxed);
                            let _ = clock_tx.send(Some((offset, rtt)));
                        }
                        let rstats = clock.rtt_stats();
                        c.rtt_min_us.store(rstats.min_us, Ordering::Relaxed);
                        c.rtt_p50_us.store(rstats.p50_us, Ordering::Relaxed);
                        c.rtt_p95_us.store(rstats.p95_us, Ordering::Relaxed);
                        c.rtt_jitter_us.store(rstats.jitter_us, Ordering::Relaxed);
                    }
                    Message::SecondFactorWrong { left } => Ask::fire(&asks, Some(left)),
                    Message::Error { code, message } => {
                        let _ = failed.send(format!("{code}: {message}"));
                    }
                    m @ (Message::CursorClick { .. } | Message::PointerCurve { .. } | Message::OutputVolumeState { .. } | Message::SoundFormat { .. } | Message::CameraKeyframe | Message::Status { .. } | Message::FileResult { .. } | Message::Features { .. } | Message::Display { .. }) => {
                        let _ = epoch_tx.send(FromHost::Message(m));
                    }
                    _ => {}
                }
            }
        });
        // Blobs in: each on a stream the host opens. The channel is short, so a slow app holds
        // the sender back rather than filling memory.
        let (blob_tx, blob_rx) = tokio::sync::mpsc::channel::<BlobEvent>(16);
        let (blob_stop_tx, mut blob_stop_rx) = tokio::sync::watch::channel(false);
        let blob_stop_flag = Arc::new(AtomicBool::new(false));
        let blob_conn = conn.clone();
        tokio::spawn(async move {
            let mut id = 0u32;
            let mut blob_tasks = tokio::task::JoinSet::new();
            loop {
                while blob_tasks.try_join_next().is_some() {}
                let mut stream = tokio::select! {
                    biased;
                    _ = blob_stop_rx.changed() => break,
                    res = blob_conn.accept_uni() => match res {
                        Ok(s) => s,
                        Err(_) => break,
                    },
                };
                id = id.wrapping_add(1);
                let (tx, id) = (blob_tx.clone(), id);
                let mut stop = blob_stop_rx.clone();
                blob_tasks.spawn(async move {
                    tokio::select! {
                        biased;
                        _ = stop.changed() => {}
                        _ = async {
                            let mut kind = [0u8; 1];
                            if stream.read_exact(&mut kind).await.is_err() || kind[0] < media::BLOB_FIRST {
                                return;
                            }
                            blob::receive(stream, kind[0], id, move |event| {
                                let tx = tx.clone();
                                async move { tx.send(event).await.is_ok() }
                            })
                            .await;
                        } => {}
                    }
                });
            }
            blob_tasks.abort_all();
        });
        // Input out.
        let (input, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
        let input_conn = conn.clone();
        tokio::spawn(async move {
            let Ok(mut stream) = input_conn.open_uni().await else { return };
            let _ = stream.set_priority(10);
            let mut buf = Vec::new();
            while let Some(e) = input_rx.recv().await {
                buf.clear();
                e.write(&mut buf);
                // Take whatever else is waiting, so a burst goes out as one write.
                while let Ok(more) = input_rx.try_recv() {
                    more.write(&mut buf);
                }
                if stream.write_all(&buf).await.is_err() {
                    break;
                }
            }
        });
        // Decoupled sound & blob workers when the Handler provides independent sinks (e.g. FFI
        // `RmCallbacks`): blocking file I/O or audio decoding never stalls the video datagram loop,
        // and both workers are joined cleanly before `handler.closed` runs.
        let sound_stop_flag = Arc::new(AtomicBool::new(false));
        let (sound_tx, sound_worker) = match handler.take_sound_sink() {
            Some(mut sink) => {
                let (tx, mut rx) = tokio::sync::mpsc::channel::<(Packet, u8)>(64);
                let stop_flag = Arc::clone(&sound_stop_flag);
                let worker = tokio::task::spawn_blocking(move || {
                    while let Some((packet, flags)) = rx.blocking_recv() {
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        sink(&packet, flags);
                    }
                });
                (Some(tx), Some(worker))
            }
            None => (None, None),
        };
        let (mut inline_blob_rx, blob_worker) = match handler.take_blob_sink() {
            Some(mut sink) => {
                let mut rx = blob_rx;
                let stop_flag = Arc::clone(&blob_stop_flag);
                let worker = tokio::task::spawn_blocking(move || {
                    while let Some(event) = rx.blocking_recv() {
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        sink(&event);
                    }
                });
                (None, Some(worker))
            }
            None => (Some(blob_rx), None),
        };
        // Video in.
        let video = conn.clone();
        let c = counters.clone();
        let video_input_dgram = Arc::clone(&input_dgram);
        let mut pending_wan_caps_after_2fa = host_has_any_wan_cap && host_second_factor;
        tokio::spawn(async move {
            let mut v = VideoReceiveState {
                r: Reassembler::new(),
                timings: PendingTimings::default(),
                started: false,
                need_key: true,
                missed: None,
                asked: None,
                freeze_start: None,
                lost_seq: 0,
                last_feedback_at: Instant::now(),
                fb_frames: 0,
                fb_prev_repaired: 0,
                fb_prev_lost: 0,
                fb_prev_reorder_saved: 0,
                host_has_lost_dgram,
                host_has_wan_feedback,
                host_has_frag_nack,
                last_delivered_or_lost: None,
                partial_frames: std::collections::BTreeSet::new(),
                nacked_frames: std::collections::BTreeMap::new(),
                nack_poll_at: None,
                o_delay,
            };
            let mut dropped = 0u32;
            // The second display's picture: put together apart, and mended more simply (a
            // keyframe is asked for after any loss).
            let mut second = Reassembler::of(KIND_VIDEO2);
            let (mut started2, mut need_key2, mut asked2) = (false, true, None::<Instant>);
            // Datagrams that came ahead of the `stream` message they belong to (the two travel
            // apart and may arrive in either order): kept until it has come. Without this the
            // first frames of a picture, its keyframe among them, are thrown away, and on a
            // desktop where nothing moves no other frame follows.
            let mut early = std::collections::VecDeque::new();
            // The same for the second display's picture, whose first frame is as likely to
            // be its only one.
            let mut early2 = std::collections::VecDeque::new();
            let mut replay = std::collections::VecDeque::new();
            let mut cursor_feedback = cursor_feedback::Receiver::default();
            let mut feedback_tick = tokio::time::interval(Duration::from_millis(200));
            feedback_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let reason = loop {
                // Dynamically adjust reorder grace based on observed min RTT (0 ms on LAN,
                // extended briefly only while an in-flight selective NACK is awaiting repair).
                v.update_reorder_grace(Instant::now(), &video, &c);
                // Kept datagrams go first, in the order they came.
                let d = if let Some(d) = replay.pop_front() {
                    d
                } else {
                    let expiry_std = v.r.next_expiry();
                    let expiry = expiry_std.map(tokio::time::Instant::from_std);
                    let nack_poll_std = v.nack_poll_at;
                    let nack_poll = nack_poll_std.map(tokio::time::Instant::from_std);
                    tokio::select! {
                        biased;
                        Some(reason) = closed_rx.recv() => break reason,
                        Some(m) = epoch_rx.recv() => match m {
                            FromHost::Stream(info) => {
                                v.r.reset(info.epoch);
                                v.started = true;
                                v.need_key = true;
                                v.missed = None;
                                v.asked = None;
                                v.freeze_start = None;
                                v.last_delivered_or_lost = None;
                                v.partial_frames.clear();
                                v.nacked_frames.clear();
                                v.nack_poll_at = None;
                                if pending_wan_caps_after_2fa {
                                    pending_wan_caps_after_2fa = false;
                                    let _ = ctl_tx.try_send(Message::Features { features: client_wan_caps.clone() });
                                }
                                handler.stream(&info);
                                if let Some((c, motion)) = cursor_feedback.stream(info.epoch) {
                                    handler.cursor_at_motion(c.x, c.y, c.visible, motion);
                                }
                                replay.extend(early.drain(..));
                                continue;
                            }
                            FromHost::Stream2(info) => {
                                second.reset(info.epoch);
                                (started2, need_key2, asked2) = (true, true, None);
                                // Recreating the host's second monitor resets its pointer target
                                // to display 0, so allow the viewer to re-sync `Event::Display(1)`.
                                video_input_dgram.lock().unwrap().reset_display_target();
                                handler.stream2(&info);
                                replay.extend(early2.drain(..));
                                continue;
                            }
                            FromHost::Cursor(shape) => {
                                handler.cursor_shape(&shape);
                                continue;
                            }
                            FromHost::Message(m) => {
                                if let Message::Features { features } = &m {
                                    v.host_has_frag_nack = features.iter().any(|f| f == CAP_FRAG_NACK);
                                    v.host_has_lost_dgram = features.iter().any(|f| f == CAP_LOST_DGRAM);
                                    v.host_has_wan_feedback = features.iter().any(|f| f == CAP_WAN_FEEDBACK);
                                    if !v.host_has_frag_nack {
                                        v.nacked_frames.clear();
                                        v.nack_poll_at = None;
                                    }
                                }
                                if let Message::CursorClick { epoch, click, motion, x, y, .. } = &m
                                    && (!click_feedback || !v.started || *epoch != v.r.epoch() || *click == 0
                                        || click < motion || (click == motion && !combined_buttons)
                                        || !(0.0..1.0).contains(x) || !(0.0..1.0).contains(y)) {
                                    continue;
                                }
                                handler.message(&m);
                                continue;
                            }
                        },
                        Some(event) = async {
                            match inline_blob_rx.as_mut() {
                                Some(rx) => rx.recv().await,
                                None => std::future::pending().await,
                            }
                        }, if inline_blob_rx.is_some() => {
                            handler.blob(&event);
                            continue;
                        }
                        _ = async {
                            match expiry {
                                Some(at) => tokio::time::sleep_until(at).await,
                                None => std::future::pending::<()>().await,
                            }
                        }, if expiry.is_some() => {
                            let now = Instant::now().max(expiry_std.unwrap());
                            let outcome = v.r.drain_expired_outcome(now);
                            let io = VideoIo { clock_rx: &clock_rx, ctl_tx: &ctl_tx, video: &video, counters: &c };
                            v.handle_outcome(outcome, &mut *handler, &now_us, &io);
                            continue;
                        }
                        _ = async {
                            match nack_poll {
                                Some(at) => tokio::time::sleep_until(at).await,
                                None => std::future::pending::<()>().await,
                            }
                        }, if nack_poll.is_some() => {
                            let now = Instant::now().max(nack_poll_std.unwrap());
                            let io = VideoIo { clock_rx: &clock_rx, ctl_tx: &ctl_tx, video: &video, counters: &c };
                            v.poll_nacks(now, &io, true);
                            continue;
                        }
                        d = video.read_datagram() => match d {
                            Ok(d) => d,
                            Err(e) => break e.to_string(),
                        },
                        _ = feedback_tick.tick(), if v.host_has_wan_feedback && v.started => {
                            v.maybe_send_feedback(&video, &c, true);
                            continue;
                        }
                    }
                };
                if d.first() == Some(&KIND_FRAME_TIMING) {
                    v.timings.receive(&d);
                    continue;
                }
                // A picture's datagram for a stream this side hasn't heard of yet (none
                // at all, or a newer one than the one it knows): kept for when it has.
                let ahead = matches!(
                    d.first(),
                    Some(&KIND_VIDEO | &KIND_PARITY | &KIND_PARITY_INTERLEAVED)
                ) && (!v.started || d.get(2..4).is_some_and(|e| {
                    let e = u16::from_le_bytes([e[0], e[1]]);
                    e != v.r.epoch() && e.wrapping_sub(v.r.epoch()) < 0x8000
                }));
                if ahead {
                    // (A few megabytes at most: older ones give way.)
                    if early.len() >= 4096 {
                        early.pop_front();
                    }
                    early.push_back(d);
                    continue;
                }
                let ahead2 = d.first() == Some(&KIND_VIDEO2) && (!started2 || d.get(2..4).is_some_and(|e| {
                    let e = u16::from_le_bytes([e[0], e[1]]);
                    e != second.epoch() && e.wrapping_sub(second.epoch()) < 0x8000
                }));
                if ahead2 {
                    if early2.len() >= 4096 {
                        early2.pop_front();
                    }
                    early2.push_back(d);
                    continue;
                }
                if d.first() == Some(&KIND_CURSOR) {
                    if let Some((c, motion)) = cursor_feedback.receive(&d, v.started.then_some(v.r.epoch())) {
                        handler.cursor_at_motion(c.x, c.y, c.visible, motion);
                    }
                    continue;
                }
                if !v.started {
                    continue;
                }
                match d.first() {
                    Some(&KIND_VIDEO | &KIND_PARITY | &KIND_PARITY_INTERLEAVED) => {}
                    Some(&KIND_VIDEO2) => {
                        if !started2 {
                            continue;
                        }
                        let frame = match second.push(&d) {
                            Ok(Some(f)) => f,
                            Ok(None) => continue,
                            Err(e) => break format!("bad video datagram: {e}"),
                        };
                        if second.take_lost().is_some() {
                            need_key2 = true;
                        }
                        if need_key2 && !frame.key {
                            // Leans on something missed: ask for a whole picture
                            // (again, if the host has had time to answer).
                            if asked2.is_none_or(|t| t.elapsed() > Duration::from_millis(100)) && ctl_tx.try_send(Message::DisplayKeyframe { index: 1 }).is_ok() {
                                asked2 = Some(Instant::now());
                            }
                            continue;
                        }
                        need_key2 = false;
                        let age = (*clock_rx.borrow()).map(|(offset, _)| now_us() as i64 + offset - frame.capture_us as i64);
                        handler.frame2(&frame, age);
                        continue;
                    }
                    Some(&media::KIND_SOUND) => {
                        if let Ok((p, flags)) = Packet::parse_with_flags(&d) {
                            if let Some(tx) = &sound_tx {
                                let _ = tx.try_send((p, flags));
                            } else {
                                handler.sound_with_flags(&p, flags);
                            }
                        }
                        continue;
                    }
                    Some(&media::KIND_RUMBLE) => {
                        if let Ok(r) = media::Rumble::parse(&d) {
                            handler.rumble(r.pad, r.large, r.small);
                            if let Some(cb) = rumbles.lock().unwrap().as_mut() {
                                cb(r.pad, r.large, r.small);
                            }
                        }
                        continue;
                    }
                    // Something a later version sends: not for us.
                    _ => continue,
                }
                if let Some(n) = o_drop {
                    dropped += 1;
                    if dropped.is_multiple_of(n) {
                        continue;
                    }
                }
                let now = Instant::now();
                v.note_incoming_partial(&d);
                let outcome = match v.r.push_at(&d, now) {
                    Ok(outcome) => outcome,
                    Err(e) => break format!("bad video datagram: {e}"),
                };
                let io = VideoIo { clock_rx: &clock_rx, ctl_tx: &ctl_tx, video: &video, counters: &c };
                v.handle_outcome(outcome, &mut *handler, &now_us, &io);
                if !v.partial_frames.is_empty() {
                    v.poll_nacks(now, &io, false);
                }
            };
            sound_stop_flag.store(true, Ordering::Release);
            drop(sound_tx);
            blob_stop_flag.store(true, Ordering::Release);
            let _ = blob_stop_tx.send(true);
            if let Some(worker) = sound_worker {
                let _ = worker.await;
            }
            if let Some(worker) = blob_worker {
                let _ = worker.await;
            }
            handler.closed(&reason);
        });

        Ok(Self {
            runtime: None,
            tasks: tokio::runtime::Handle::current(),
            control,
            camera,
            conn,
            _endpoint: endpoint,
            magic,
            host_fp_bytes,
            telemetry,
            input,
            input_dgram,
            click_feedback,
            preview_enabled,
            motion_feedback,
            absolute_preview,
            combined_buttons,
            input_origin: clock,
            input_sync,
            counters,
            host_name,
            host_os,
            host_features,
            host_fingerprint: fingerprint,
            host_second_factor,
            second_factor: ask,
            rumble_cb,
        })
    }

    /// Be told when a virtual controller on the host receives vibration feedback (`pad` 0..3,
    /// `large` low-frequency motor 0..255, `small` high-frequency motor 0..255). Never blocks.
    pub fn on_rumble(&self, callback: impl FnMut(u8, u8, u8) + Send + 'static) {
        *self.rumble_cb.lock().unwrap() = Some(Box::new(callback));
    }

    /// Be told when the host wants a code from an authenticator app: `callback(None)` the first
    /// time, `callback(Some(n))` after a wrong one, with `n` tries left. Answer with
    /// [`Client::second_factor`]. If the host is already waiting for a code, `callback` is called at
    /// once, on this thread. It is called with a lock held: answer from another thread or just
    /// call `second_factor` (which doesn't wait), but don't set the callback again from inside it.
    pub fn on_second_factor(&self, callback: impl FnMut(Option<u32>) + Send + 'static) {
        let mut ask = self.second_factor.lock().unwrap();
        ask.callback = Some(Box::new(callback));
        if let Some(left) = ask.pending.take() {
            (ask.callback.as_mut().unwrap())(left);
        }
    }

    /// Answer the host's ask for a code (see [`Client::on_second_factor`]); with `remember` the host
    /// need not ask this device again for 30 days. A wrong code is answered with another call of the
    /// callback. Never blocks.
    pub fn second_factor(&self, code: &str, remember: bool) {
        self.send_message(Message::SecondFactor { code: code.trim().to_owned(), remember });
    }

    /// Send one of the feature messages (`sound`, `mic`, `camera`, `configure`, `clipboard`,
    /// `file_result`): see docs/PROTOCOL.md, "Features". Never blocks.
    pub fn send_message(&self, message: Message) {
        if let Message::Camera { on, .. } = &message {
            // A camera switched on starts its frames from 0 in a new epoch; switching it on or
            // off immediately cancels any stale paced camera frame in flight.
            self.camera.reset_epoch(*on);
        }
        if let Err(tokio::sync::mpsc::error::TrySendError::Full(message)) = self.control.try_send(message) {
            let control = self.control.clone();
            self.tasks.spawn(async move {
                let _ = control.send(message).await;
            });
        }
    }

    /// For sending this device's microphone from the thread that records it.
    pub fn mic_sender(&self) -> MicSender {
        MicSender(self.conn.clone())
    }

    /// Send one packet of this device's microphone (after `Message::Mic { on: true, .. }`).
    /// `seq` counts up by one per packet; `start` marks the first after a pause. Never blocks:
    /// a packet the network can't take is dropped.
    pub fn send_mic(&self, start: bool, seq: u32, time_us: u64, data: &[u8]) {
        let packet = Packet { kind: media::KIND_MIC, start, seq, time_us, data: data.to_vec() };
        let _ = self.conn.send_datagram(packet.write().into());
    }

    /// Send one whole frame of this device's camera (after `Message::Camera { on: true, .. }`):
    /// H.264 or HEVC in Annex-B form, parameter sets in front of every keyframe, no B-frames.
    /// Never blocks: fragments are paced on WAN links so camera bursts never stall input, stale
    /// queued frames are dropped when a newer frame arrives, and the host asks for a keyframe
    /// ([`Handler::message`] with `Message::CameraKeyframe`) after any loss.
    pub fn send_camera(&self, data: &[u8], key: bool, time_us: u64) {
        self.camera.enqueue(data, key, time_us);
    }

    /// For sending this device's camera from the thread that encodes it.
    pub fn camera_sender(&self) -> CameraSender {
        CameraSender(Arc::clone(&self.camera))
    }

    /// Start sending a blob (`media::BLOB_CLIPBOARD` or `media::BLOB_FILE`) with this JSON
    /// header; write its content to what comes back.
    pub fn open_blob(&self, kind: u8, header: String) -> BlobSender {
        let (sender, rx) = BlobSender::pair();
        self.tasks.spawn(blob::send(self.conn.clone(), kind, header, rx));
        sender
    }

    /// Whether the host advertised `feature` in its hello.
    pub fn host_has_feature(&self, feature: &str) -> bool {
        self.host_features.iter().any(|f| f == feature)
    }

    /// Whether the host takes pen events: it lists `pen` in its features. A client without
    /// that sends touch or mouse instead.
    pub fn host_has_pen(&self) -> bool {
        self.host_has_feature("pen")
    }

    /// Whether the host takes game controller states: it lists `gamepad` in its features.
    pub fn host_has_gamepad(&self) -> bool {
        self.host_has_feature("gamepad")
    }

    /// Whether the host accepts low-latency QUIC input datagrams (`media::KIND_INPUT`).
    pub fn host_has_input_datagrams(&self) -> bool {
        self.host_has_feature("input_datagram")
    }

    /// Whether the host accepts display Vsync-phase datagrams (`vsync_phase_v1`).
    pub fn host_has_vsync_phase(&self) -> bool {
        self.host_has_feature(CAP_VSYNC_PHASE)
    }

    /// Whether the host accepts WAN feedback and gamepad button-edge datagrams (`wan_feedback_v1`).
    pub fn host_has_wan_feedback(&self) -> bool {
        self.host_has_feature(CAP_WAN_FEEDBACK)
    }

    /// Whether the host supports selective fragment NACK retransmission (`frag_nack_v1`).
    pub fn host_has_frag_nack(&self) -> bool {
        self.host_has_feature(CAP_FRAG_NACK)
    }

    /// Send display Vsync-phase feedback (`media::VsyncDatagram`) to a host supporting
    /// `vsync_phase_v1`. Returns `true` if sent. Never blocks.
    pub fn send_vsync_phase(&self, next_vsync_host_us: u64, period_us: u32, margin_us: u32) -> bool {
        if !self.host_has_vsync_phase() || period_us == 0 {
            return false;
        }
        let dg = media::VsyncDatagram { next_vsync_host_us, period_us, margin_us };
        self.conn.send_datagram(dg.write().to_vec().into()).is_ok()
    }

    /// Relative pointer motion for captured 3D FPS mouselook: sends cumulative
    /// `InputDatagram::PointerBy` (24 B, zero head-of-line blocking, recovers arbitrary burst
    /// loss) even when ordered input preview is negotiated. Falls back to [`Client::send`] when
    /// the host does not support `input_datagram`.
    pub fn pointer_by_fps(&self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        if !self.host_has_input_datagrams() {
            self.send(Event::PointerBy { dx, dy });
            return;
        }
        let mut st = self.input_dgram.lock().unwrap();
        if dx == 0.0 && dy == 0.0 {
            if self.host_has_feature(input_preview::RELATIVE_START) {
                self.enqueue(&mut st, Event::PointerBy { dx: 0.0, dy: 0.0 }, false);
            }
            return;
        }
        match st.next_pointer_by_datagram(dx, dy) {
            Ok(Some(dg)) => {
                if self.conn.send_datagram(dg.write().into()).is_ok() {
                    return;
                }
            }
            Ok(None) => return,
            Err(()) => {}
        }
        self.enqueue(&mut st, Event::PointerBy { dx, dy }, false);
    }

    /// Send one input event. Never blocks. A pen event for a host that doesn't list `pen` (and
    /// a gamepad state for one without `gamepad`) is dropped: it would be a type the host can't
    /// read. When the host advertises `input_datagram`, high-rate `PointerBy` moves and
    /// analog-only `Gamepad` updates travel as QUIC datagrams to avoid reliable-stream
    /// head-of-line stalls on Wi-Fi.
    pub fn send(&self, event: Event) {
        self.send_tracked(event);
    }

    pub(crate) fn send_tracked(&self, event: Event) -> u64 {
        if let Event::ButtonAt { x, y, button, down } = event {
            return self.button_at(x, y, button, down).0;
        }
        if (matches!(event, Event::Pen { .. }) && !self.host_has_pen()) || (matches!(event, Event::Gamepad { .. }) && !self.host_has_gamepad()) {
            return 0;
        }
        let mut st = self.input_dgram.lock().unwrap();
        // Deduplicate redundant `Event::Display(d)` transitions so repeated display-0 calls never
        // clear `input_preview` history or reset host pointer mode.
        if let Event::Display(d) = event {
            if !st.should_send_display(d) {
                return 0;
            }
            return self.enqueue(&mut st, event, false);
        }
        if self.host_has_input_datagrams() {
            match event {
                // In preview mode the delta and the following click must share
                // one sequence, even across a lost movement and a reversal.
                Event::PointerBy { dx, dy } if !self.preview_enabled => {
                    // A capture boundary has no displacement. It must precede
                    // the first button on the reliable stream.
                    if dx == 0.0 && dy == 0.0 && self.host_has_feature(input_preview::RELATIVE_START) {
                        return self.enqueue(&mut st, event, false);
                    }
                    match st.next_pointer_by_datagram(dx, dy) {
                        Ok(Some(dg)) => {
                            if self.conn.send_datagram(dg.write().into()).is_ok() {
                                return 0;
                            }
                        }
                        Ok(None) => return 0,
                        Err(()) => {}
                    }
                }
                Event::Gamepad { pad, flags, buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } => {
                    let idx = pad as usize;
                    if idx < st.pad_seq.len() {
                        let clean_flags = flags & !media::FLAG_BUTTON_EDGE;
                        let prev = st.pad_discrete[idx];
                        let discrete_changed = prev != Some((clean_flags, buttons));
                        st.pad_discrete[idx] = Some((clean_flags, buttons));

                        if !discrete_changed {
                            st.pad_seq[idx] = st.pad_seq[idx].wrapping_add(1);
                            let dg = media::InputDatagram::Gamepad {
                                pad,
                                flags: clean_flags,
                                seq: st.pad_seq[idx],
                                buttons,
                                left_trigger,
                                right_trigger,
                                left_x,
                                left_y,
                                right_x,
                                right_y,
                            };
                            if self.conn.send_datagram(dg.write().into()).is_ok() {
                                return 0;
                            }
                        } else if self.host_has_wan_feedback() {
                            // Send discrete button and connect/disconnect edges immediately via
                            // unreliable datagram with `FLAG_BUTTON_EDGE` (plus 1 redundant copy
                            // ~4 ms later on WAN `rtt >= 8 ms`) for 0 ms HoL blocking, AND ALSO
                            // fall through to enqueue on the reliable input stream so a dropped
                            // button release can never leave a button permanently held.
                            let wan_dup = self.counters.latest_or_min_rtt_us(&self.conn) >= 8_000;
                            st.pad_seq[idx] = st.pad_seq[idx].wrapping_add(1);
                            let dg = media::InputDatagram::Gamepad {
                                pad,
                                flags: clean_flags | media::FLAG_BUTTON_EDGE,
                                seq: st.pad_seq[idx],
                                buttons,
                                left_trigger,
                                right_trigger,
                                left_x,
                                left_y,
                                right_x,
                                right_y,
                            };
                            let wire = dg.write();
                            let sent = self.conn.send_datagram(wire.clone().into()).is_ok();
                            if sent && wan_dup {
                                let dup_conn = self.conn.clone();
                                self.tasks.spawn(async move {
                                    tokio::time::sleep(Duration::from_millis(4)).await;
                                    let _ = dup_conn.send_datagram(wire.into());
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.enqueue(&mut st, event, false)
    }

    // All senders hold the same lock through enqueue, including on legacy connections.
    fn enqueue(&self, st: &mut InputDatagramSender, event: Event, preview_absolute: bool) -> u64 {
        if self.preview_enabled && let Some(packet) = st.preview.record(&event, preview_absolute) {
            let _ = self.conn.send_datagram(packet.into());
        }
        if self.input.send(event).is_err() || !self.preview_enabled { return 0; }
        st.preview.position()
    }

    /// The ordered stream position is available even if the host only acknowledges relative moves.
    pub fn pointer_to_tracked(&self, x: f32, y: f32) -> u64 {
        let mut st = self.input_dgram.lock().unwrap();
        self.enqueue(&mut st, Event::PointerTo { x, y }, self.absolute_preview)
    }

    /// Keep a relative move ordered with buttons even without input previews.
    /// Returns its one-based stream position or zero on the legacy path.
    pub fn pointer_by_tracked(&self, dx: f32, dy: f32) -> u64 {
        if !self.motion_feedback {
            self.send(Event::PointerBy { dx, dy });
            return 0;
        }
        let mut st = self.input_dgram.lock().unwrap();
        self.enqueue(&mut st, Event::PointerBy { dx, dy }, false)
    }

    /// Send a down exactly once. Zero means the host won't provide a dedicated receipt.
    pub fn button_tracked(&self, button: Button) -> u64 {
        let id = self.send_tracked(Event::Button { button, down: true });
        if self.click_feedback { id } else { 0 }
    }

    /// Return the motion and down receipt IDs. One combined record shares a single position.
    pub fn button_at(&self, x: f32, y: f32, button: Button, down: bool) -> (u64, u64) {
        let (motion, id) = self.positioned_edge(x, y, button, down);
        (motion, if down && self.click_feedback { id } else { 0 })
    }

    // Both positions are useful for timing even when receipts are disabled.
    pub(crate) fn positioned_edge(&self, x: f32, y: f32, button: Button, down: bool) -> (u64, u64) {
        if !(0.0..1.0).contains(&x) || !(0.0..1.0).contains(&y) {
            if !down { self.send(Event::Button { button, down }); }
            return (0, 0);
        }
        let mut st = self.input_dgram.lock().unwrap();
        if self.combined_buttons {
            let id = self.enqueue(&mut st, Event::ButtonAt { x, y, button, down }, true);
            return (id, id);
        }
        // The button's preview carries both records, even with absolute motion enabled.
        let motion = self.enqueue(&mut st, Event::PointerTo { x, y }, false);
        let id = self.enqueue(&mut st, Event::Button { button, down }, false);
        (motion, id)
    }

    /// Host session time and the round trip of the clock sample used to estimate it.
    /// Read only for opt-in timing. Never send a ping or wait for a reply here.
    pub(crate) fn input_clock(&self) -> Option<(u64, u64)> {
        self.latest_round_trip_us()?;
        let (offset, rtt) = (*self.input_sync.borrow())?;
        let us = (self.input_origin.elapsed().as_micros() as i64).checked_add(offset)?;
        (us > 0).then_some((us as u64, rtt))
    }

    /// The latest ping round trip. Expire it after three missed one-second pings.
    pub fn latest_round_trip_us(&self) -> Option<u32> {
        self.counters.latest_pong_us()
    }

    pub fn stats(&self) -> Stats {
        Stats {
            lost: self.counters.lost.load(Ordering::Relaxed),
            keyframe_requests: self.counters.requests.load(Ordering::Relaxed),
            round_trip_us: self.counters.rtt.load(Ordering::Relaxed),
            repaired: self.counters.repaired.load(Ordering::Relaxed).min(u32::MAX as u64) as u32,
        }
    }

    /// Extended WAN transport, reassembly, RTT percentile, and freeze telemetry.
    pub fn wan_stats(&self) -> WanStats {
        let snap = self.telemetry.snapshot();
        let rtt_min = self.counters.rtt_min_us.load(Ordering::Relaxed);
        WanStats {
            repaired: self.counters.repaired.load(Ordering::Relaxed),
            reorder_saved: self.counters.reorder_saved.load(Ordering::Relaxed),
            reorder_evicted: self.counters.reorder_evicted.load(Ordering::Relaxed),
            ooo_packets: self.counters.ooo_packets.load(Ordering::Relaxed),
            last_fragment_spread_us: self.counters.last_fragment_spread_us.load(Ordering::Relaxed),
            max_datagram_size: self.conn.max_datagram_size().unwrap_or(0) as u32,
            rtt_min_us: if rtt_min > 0 { rtt_min } else { snap.min_rtt_us },
            rtt_p50_us: self.counters.rtt_p50_us.load(Ordering::Relaxed),
            rtt_p95_us: self.counters.rtt_p95_us.load(Ordering::Relaxed),
            rtt_jitter_us: self.counters.rtt_jitter_us.load(Ordering::Relaxed),
            freeze_ms_total: self.counters.freeze_ms_total.load(Ordering::Relaxed),
            freeze_ms_max: self.counters.freeze_ms_max.load(Ordering::Relaxed),
            estimated_bps: snap.estimated_bps,
            queuing_delay_us: snap.queuing_delay_us,
            ecn_ce_events: snap.ecn_ce_events,
            nack_sent: self.counters.nack_sent.load(Ordering::Relaxed),
            nack_repaired: self.counters.nack_repaired.load(Ordering::Relaxed),
        }
    }

    /// Active transport path (`Direct`, `RelayedUdp`, or `RelayedTls`).
    pub fn connection_path(&self) -> ConnectionPath {
        match (self.magic.as_deref(), self.host_fp_bytes) {
            (Some(magic), Some(fp)) => ConnectionPath::from_peer_path(magic.peer_path(&fp)),
            (Some(_), None) => ConnectionPath::Unknown,
            (None, _) => ConnectionPath::Direct,
        }
    }

    pub fn relay_status(&self) -> RelayStatus {
        RelayStatus::from_magic(self.magic.as_deref())
    }

    /// Leave. The handler's `closed` is called before this returns or shortly after.
    /// The code the host closed the connection with (0 it stopped or another device took over,
    /// 1 something failed, [`CLOSE_DROPPED`], [`CLOSE_REVOKED`]). `None` while the connection
    /// is up, and when it ended some other way (the network, this side leaving).
    pub fn close_code(&self) -> Option<u32> {
        remoteman_transport::closed_with(&self.conn)
    }

    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.conn.close(0u32.into(), b"done");
        if let Some(rt) = self.runtime.take() {
            // Let the goodbye reach the host before the runtime goes; otherwise the host only
            // notices after its idle timeout, and the virtual monitor lingers until then.
            let endpoint = self._endpoint.clone();
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_millis(500), endpoint.wait_idle()).await });
            rt.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod cursor_motion_tests {
    use super::*;
    use std::ffi::c_void;

    #[test]
    fn cursor_motion_callback_preserves_zero_and_scopes_the_id() {
        extern "C" fn record(ctx: *mut c_void, _: f32, _: f32, _: u8) {
            let results = unsafe { &mut *ctx.cast::<Vec<u64>>() };
            results.push(ffi::rm_current_cursor_motion());
        }
        let mut results = Vec::<u64>::new();
        let mut callbacks = ffi::RmCallbacks {
            ctx: std::ptr::from_mut(&mut results).cast(), on_frame: None, on_frame2: None,
            on_stream: None, on_closed: None, on_cursor_shape: None, on_cursor_at: Some(record), on_message: None,
            on_sound: None, on_blob: None, on_stage: None, on_pairing: None, on_stream2: None,
        };
        for id in [Some(0), Some(1 << 40), None] {
            callbacks.cursor_at_motion(0.5, 0.5, true, id);
            assert_eq!(ffi::rm_current_cursor_motion(), u64::MAX);
        }
        assert_eq!(results, [0, 1 << 40, u64::MAX]);
    }
}

#[cfg(test)]
mod frame_timing_tests {
    use super::*;
    use std::ffi::c_void;

    const TIMING: FrameTiming = FrameTiming {
        epoch: 7, number: 12, capture_us: 100, encode_start_us: 101, encode_end_us: 115, send_us: 119,
    };

    fn frame() -> Frame {
        Frame {
            epoch: TIMING.epoch, number: TIMING.number, capture_us: TIMING.capture_us,
            key: true, recovery: false, data: vec![1],
        }
    }

    #[test]
    fn only_a_complete_match_consumes_the_timing() {
        let mut pending = PendingTimings::default();
        pending.receive(&[KIND_FRAME_TIMING]);
        pending.receive(&FrameTiming { send_us: 110, ..TIMING }.write());
        assert_eq!(pending.take(&frame()), None);
        pending.receive(&TIMING.write());
        pending.receive(&FrameTiming { number: 13, capture_us: 101, ..TIMING }.write());
        assert_eq!(pending.take(&Frame { epoch: 8, ..frame() }), None);
        assert_eq!(pending.take(&Frame { number: 13, ..frame() }), None);
        assert_eq!(pending.take(&Frame { capture_us: 101, ..frame() }), None);
        assert_eq!(pending.take(&frame()), Some(TIMING));
        assert_eq!(pending.take(&frame()), None);
    }

    #[test]
    fn lost_frames_cannot_grow_the_buffer() {
        let mut pending = PendingTimings::default();
        for i in 0..=PendingTimings::LIMIT {
            pending.receive(&FrameTiming { number: TIMING.number + i as u32, ..TIMING }.write());
        }
        assert_eq!(pending.0.len(), PendingTimings::LIMIT);
        assert_eq!(pending.take(&frame()), None);
        assert!(pending.take(&Frame { number: TIMING.number + 1, ..frame() }).is_some());
    }

    #[test]
    fn existing_handlers_receive_frames_with_or_without_timing() {
        #[derive(Default)]
        struct Viewer(Vec<Option<i64>>);
        impl Handler for Viewer {
            fn stream(&mut self, _: &StreamInfo) {}
            fn frame(&mut self, _: &Frame, age: Option<i64>) { self.0.push(age); }
            fn closed(&mut self, _: &str) {}
        }
        let mut viewer = Viewer::default();
        viewer.frame_with_timing(&frame(), None, None, None);
        viewer.frame_with_timing(&frame(), Some(23), Some(&TIMING), Some(6));
        assert_eq!(viewer.0, [None, Some(23)]);
    }

    #[test]
    fn c_timing_is_scoped_to_the_primary_callback_and_its_thread() {
        fn read() -> (i32, [u64; 4]) {
            let [mut start, mut end, mut send, mut rtt] = [u64::MAX; 4];
            let valid = unsafe { ffi::rm_current_frame_timing(&mut start, &mut end, &mut send, &mut rtt) };
            (valid, [start, end, send, rtt])
        }
        extern "C" fn record(ctx: *mut c_void, _: *const u8, _: usize, _: u8, _: u32, _: u64, _: i64) {
            let results = unsafe { &mut *ctx.cast::<Vec<(i32, [u64; 4])>>() };
            results.push(read());
            if results.len() == 1 {
                results.push(std::thread::spawn(read).join().unwrap());
            }
        }
        let mut results = Vec::<(i32, [u64; 4])>::new();
        let mut callbacks = ffi::RmCallbacks {
            ctx: std::ptr::from_mut(&mut results).cast(), on_frame: Some(record), on_frame2: Some(record),
            on_stream: None, on_closed: None, on_cursor_shape: None, on_cursor_at: None, on_message: None,
            on_sound: None, on_blob: None, on_stage: None, on_pairing: None, on_stream2: None,
        };
        callbacks.frame_with_timing(&frame(), Some(23), Some(&TIMING), Some(6));
        assert_eq!(read(), (0, [0; 4]));
        callbacks.frame_with_timing(&frame(), Some(25), None, Some(8));
        callbacks.frame_with_timing(&frame(), None, Some(&TIMING), None);
        callbacks.frame2(&frame(), Some(29));
        assert_eq!(results, [
            (1, [101, 115, 119, 6]), (0, [0; 4]), (0, [0, 0, 0, 8]),
            (1, [101, 115, 119, 0]), (0, [0; 4]),
        ]);
    }
}

#[cfg(test)]
mod wan_client_tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex};

    #[test]
    fn event_display_dedup_guards_initial_zero_and_allows_real_switches() {
        let mut st = InputDatagramSender::default();
        // Host already starts on display 0: initial Display(0) is skipped so it never clears
        // input_preview history or resets host pointer mode.
        assert!(!st.should_send_display(0));
        assert!(!st.should_send_display(0));
        // Switching to display 1 IS sent, and repeated Display(1) is skipped.
        assert!(st.should_send_display(1));
        assert!(!st.should_send_display(1));
        // Switching back to display 0 IS sent, and repeated Display(0) is skipped.
        assert!(st.should_send_display(0));
        assert!(!st.should_send_display(0));
        // After Stream2 restart resets target to 0, Display(1) can be sent again, while Display(0)
        // stays deduplicated.
        assert!(st.should_send_display(1));
        st.reset_display_target();
        assert!(!st.should_send_display(0));
        assert!(st.should_send_display(1));
    }

    #[test]
    fn pointer_by_fps_builds_cumulative_datagrams_independently_per_display() {
        let mut st = InputDatagramSender::default();
        assert_eq!(
            st.next_pointer_by_datagram(1.5, -2.25),
            Ok(Some(media::InputDatagram::PointerBy {
                display: 0,
                seq: 1,
                cum_dx_q8: 384,
                cum_dy_q8: -576,
            }))
        );
        // Zero quantized delta emits nothing and does not advance sequence.
        assert_eq!(st.next_pointer_by_datagram(0.0, 0.0), Ok(None));
        assert_eq!(
            st.next_pointer_by_datagram(-0.5, 0.25),
            Ok(Some(media::InputDatagram::PointerBy {
                display: 0,
                seq: 2,
                cum_dx_q8: 256,
                cum_dy_q8: -512,
            }))
        );
        // Switching to display 1 uses display 1's own independent cumulative counters.
        assert!(st.should_send_display(1));
        assert_eq!(
            st.next_pointer_by_datagram(10.0, 20.0),
            Ok(Some(media::InputDatagram::PointerBy {
                display: 1,
                seq: 1,
                cum_dx_q8: 2560,
                cum_dy_q8: 5120,
            }))
        );
    }

    #[test]
    fn reorder_grace_and_lost_retry_scale_with_rtt() {
        assert_eq!(reorder_grace_for_rtt_us(0), Duration::ZERO);
        assert_eq!(reorder_grace_for_rtt_us(2_000), Duration::ZERO);
        assert_eq!(reorder_grace_for_rtt_us(4_999), Duration::ZERO);
        assert_eq!(reorder_grace_for_rtt_us(5_000), Duration::from_millis(2));
        assert_eq!(reorder_grace_for_rtt_us(12_000), Duration::from_millis(3));
        assert_eq!(reorder_grace_for_rtt_us(16_000), Duration::from_millis(4));
        assert_eq!(reorder_grace_for_rtt_us(40_000), Duration::from_millis(5));

        assert_eq!(lost_retry_interval(0), Duration::from_millis(40));
        assert_eq!(lost_retry_interval(20_000), Duration::from_millis(40));
        assert_eq!(lost_retry_interval(40_000), Duration::from_millis(60));
        assert_eq!(lost_retry_interval(100_000), Duration::from_millis(150));
        assert_eq!(lost_retry_interval(300_000), Duration::from_millis(250));
    }

    #[test]
    fn reassembler_reorder_grace_and_interleaved_fec_rescue_in_order() {
        let mut r = Reassembler::new();
        r.reset(1);
        r.set_reorder_grace(reorder_grace_for_rtt_us(16_000));
        assert_eq!(r.reorder_grace(), Duration::from_millis(4));

        let f0 = Frame {
            key: true,
            recovery: false,
            epoch: 1,
            number: 0,
            capture_us: 1000,
            data: (0..20_000usize).map(|i| (i * 37) as u8).collect(),
        };
        let f1 = Frame {
            key: false,
            recovery: false,
            epoch: 1,
            number: 1,
            capture_us: 17_666,
            data: (0..4_000usize).map(|i| (i * 13 + 7) as u8).collect(),
        };
        let d0 = remoteman_proto::video::fragment_with_interleaved_parity(1156, &f0, 4, 10);
        let d1 = remoteman_proto::video::fragment_with_interleaved_parity(1156, &f1, 4, 10);
        assert!(d0.iter().any(|p| p.first() == Some(&KIND_PARITY_INTERLEAVED)));

        let t0 = Instant::now();
        // Deliver frame 0 except a 4-packet consecutive burst (indices 2..6), which interleaved
        // parity will repair once the trailing parity datagrams arrive. Hold back the parity
        // packets so frame 1 completes first and sits inside the 4 ms reorder grace window.
        let (d0_data, d0_parity): (Vec<_>, Vec<_>) =
            d0.into_iter().partition(|p| p.first() == Some(&KIND_VIDEO));
        for (idx, pkt) in d0_data.iter().enumerate() {
            if (2..6).contains(&idx) {
                continue;
            }
            let out = r.push_at(pkt, t0).unwrap();
            assert!(out.frames.is_empty());
        }
        // Frame 1 arrives completely before frame 0's parity: held by reorder grace (not evicted!).
        for pkt in &d1 {
            let out = r.push_at(pkt, t0 + Duration::from_millis(1)).unwrap();
            assert!(out.frames.is_empty());
            assert_eq!(out.missed, None);
        }
        assert!(r.next_expiry().is_some());

        // Now frame 0's interleaved parity arrives within the 4 ms grace window: repairs all 4
        // consecutive missing fragments and releases [frame 0, frame 1] in order with 0 loss!
        let mut delivered = Vec::new();
        for pkt in &d0_parity {
            let out = r.push_at(pkt, t0 + Duration::from_millis(2)).unwrap();
            assert_eq!(out.missed, None);
            delivered.extend(out.frames);
        }
        assert_eq!(delivered.len(), 2);
        assert_eq!(delivered[0], f0);
        assert_eq!(delivered[1], f1);
        assert_eq!(r.next_expiry(), None);
        let stats = r.stats();
        assert_eq!(stats.repaired, 4);
        assert_eq!(stats.reorder_saved, 1);
        assert_eq!(stats.reorder_evicted, 0);
    }

    #[test]
    fn sound_flags_and_decoupled_sinks_scope_correctly() {
        extern "C" fn record_sound(
            ctx: *mut c_void,
            _data: *const u8,
            _len: usize,
            start: u8,
            seq: u32,
            _time_us: u64,
        ) {
            let log = unsafe { &mut *ctx.cast::<Vec<(u32, u8, u8)>>() };
            log.push((seq, start, ffi::rm_current_sound_flags()));
        }
        let mut log = Vec::<(u32, u8, u8)>::new();
        let mut callbacks = ffi::RmCallbacks {
            ctx: std::ptr::from_mut(&mut log).cast(),
            on_stream: None,
            on_frame: None,
            on_closed: None,
            on_cursor_shape: None,
            on_cursor_at: None,
            on_message: None,
            on_sound: Some(record_sound),
            on_blob: None,
            on_stage: None,
            on_pairing: None,
            on_stream2: None,
            on_frame2: None,
        };
        assert_eq!(ffi::rm_current_sound_flags(), 0);
        let p0 = Packet { kind: media::KIND_SOUND, start: true, seq: 1, time_us: 100, data: vec![1, 2] };
        let p1 = Packet { kind: media::KIND_SOUND, start: false, seq: 2, time_us: 110, data: vec![3, 4] };
        callbacks.sound_with_flags(&p0, media::FLAG_START);
        assert_eq!(ffi::rm_current_sound_flags(), 0);
        let mut sink = callbacks.take_sound_sink().expect("sound sink");
        sink(&p1, media::FLAG_RED);
        assert_eq!(ffi::rm_current_sound_flags(), 0);
        assert_eq!(log, [(1, 1, media::FLAG_START), (2, 0, media::FLAG_RED)]);
    }

    #[test]
    fn wan_stats_pointer_by_fps_and_display_dedup_work_end_to_end() {
        use crate::host::{Accept, ClientInfo, Host, HostHandler, HostOptions, Link};
        const MODE: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };

        struct Desk {
            events: Arc<Mutex<Vec<Event>>>,
        }
        impl HostHandler for Desk {
            fn connected(&mut self, _: &ClientInfo, _: Link) -> Result<Accept, String> {
                Ok(Accept {
                    mode: MODE,
                    width: 1280,
                    height: 720,
                    refresh: 60,
                    colour: "bt709".into(),
                    sdr_white: 0,
                    peak: 0,
                })
            }
            fn keyframe(&mut self) {}
            fn input(&mut self, event: Event) {
                self.events.lock().unwrap().push(event);
            }
            fn left(&mut self) {}
        }
        struct Noop;
        impl Handler for Noop {
            fn stream(&mut self, _: &StreamInfo) {}
            fn frame(&mut self, _: &Frame, _: Option<i64>) {}
            fn closed(&mut self, _: &str) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::<Event>::new()));
        let host = Host::start(
            HostOptions {
                listen: "127.0.0.1:0".parse().unwrap(),
                state: dir.path().join("host"),
                name: "wan-test-host".into(),
                os: "macos".into(),
                features: vec!["video".into(), "input".into(), "cursor".into()],
                pair: true,
                input_mode: InputMode::Clicks,
                test_drop_one_in: None,
                wan_relay: None,
            },
            Desk { events: Arc::clone(&events) },
        )
        .unwrap();

        let client = Client::connect(
            Options {
                host: host.address.to_string(),
                state: dir.path().join("client"),
                name: "wan-test-client".into(),
                pair: true,
                display: Display {
                    width: 1280,
                    height: 720,
                    scale: 1.0,
                    refresh: 60,
                    placement: Default::default(),
                    hdr: false,
                    headroom: 0.0,
                },
                decoders: vec![MODE],
                input_mode: InputMode::Clicks,
                test_drop_one_in: None,
                test_delay_lost_ms: None,
                cursor: true,
                unlock: None,
                attach_only: false,
                wan_relay: None, expect_fingerprint: None,
            },
            Noop,
        )
        .unwrap();

        assert!(client.preview_enabled, "Clicks mode must negotiate input_preview_v1");

        // Null and invalid-argument checks on new FFI helpers.
        let mut wan = ffi::RmWanStats::default();
        assert_eq!(unsafe { ffi::rm_client_wan_stats(std::ptr::null(), &mut wan) }, 0);
        assert_eq!(unsafe { ffi::rm_client_wan_stats(&client, std::ptr::null_mut()) }, 0);
        assert_eq!(unsafe { ffi::rm_client_send_vsync(std::ptr::null(), 1000, 8333, 1500) }, 0);
        assert_eq!(unsafe { ffi::rm_client_send_vsync(&client, 1000, 0, 1500) }, 0);
        // Host advertises vsync_phase_v1, so sending a valid VsyncDatagram succeeds.
        assert!(client.host_has_vsync_phase());
        assert_eq!(unsafe { ffi::rm_client_send_vsync(&client, 1000, 8333, 1500) }, 1);

        // Redundant Event::Display(0) calls must be suppressed, while pointer_by_fps sends
        // cumulative InputDatagram::PointerBy even when preview_enabled == true!
        client.send(Event::Display(0));
        client.send(Event::Display(0));
        unsafe {
            ffi::rm_client_pointer_by_fps(&client, 12.5, -6.25);
            ffi::rm_client_pointer_by_fps(&client, 7.5, 1.25);
        }

        // Wait for at least one Ping/Pong and the cumulative FPS deltas to arrive.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let ok = unsafe { ffi::rm_client_wan_stats(&client, &mut wan) };
            assert_eq!(ok, 1);
            let evs = events.lock().unwrap();
            let (sx, sy) = evs.iter().fold((0.0f32, 0.0f32), |(x, y), e| match e {
                Event::PointerBy { dx, dy } => (x + *dx, y + *dy),
                _ => (x, y),
            });
            if wan.rtt_min_us > 0 && (sx - 20.0).abs() < 0.01 && (sy - (-5.0)).abs() < 0.01 {
                break;
            }
            drop(evs);
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(wan.max_datagram_size >= 1100, "unexpected max_datagram_size: {}", wan.max_datagram_size);
        assert!(wan.rtt_min_us > 0, "expected RTT sample in wan_stats: {wan:?}");
        assert!(wan.rtt_p50_us >= wan.rtt_min_us);
        assert!(wan.rtt_p95_us >= wan.rtt_p50_us);

        let evs = events.lock().unwrap().clone();
        assert!(
            !evs.iter().any(|e| matches!(e, Event::Display(0))),
            "redundant Display(0) should not have been sent on the wire: {evs:?}"
        );
        let (sx, sy) = evs.iter().fold((0.0f32, 0.0f32), |(x, y), e| match e {
            Event::PointerBy { dx, dy } => (x + *dx, y + *dy),
            _ => (x, y),
        });
        assert!((sx - 20.0).abs() < 0.01, "expected sum_dx=20.0, got {sx} ({evs:?})");
        assert!((sy - (-5.0)).abs() < 0.01, "expected sum_dy=-5.0, got {sy} ({evs:?})");

        client.close();
        host.stop();
    }

    #[test]
    fn non_red_handler_filters_sound_red_cap_and_unpacks_red_fallback_safely() {
        #[derive(Default)]
        struct PlainViewer(Vec<Vec<u8>>);
        impl Handler for PlainViewer {
            fn stream(&mut self, _: &StreamInfo) {}
            fn frame(&mut self, _: &Frame, _: Option<i64>) {}
            fn sound(&mut self, packet: &Packet) {
                self.0.push(packet.data.clone());
            }
            fn closed(&mut self, _: &str) {}
        }

        let mut viewer = PlainViewer::default();
        assert!(!viewer.supports_sound_red());
        assert!(!client_wan_capabilities(false).iter().any(|c| c == CAP_SOUND_RED));
        assert!(client_wan_capabilities(true).iter().any(|c| c == CAP_SOUND_RED));

        let callbacks = ffi::RmCallbacks {
            ctx: std::ptr::null_mut(),
            on_stream: None,
            on_frame: None,
            on_closed: None,
            on_cursor_shape: None,
            on_cursor_at: None,
            on_message: None,
            on_sound: None,
            on_blob: None,
            on_stage: None,
            on_pairing: None,
            on_stream2: None,
            on_frame2: None,
        };
        assert_eq!(callbacks.supports_sound_red(), cfg!(target_vendor = "apple"));

        // Belt-and-suspenders: even if a RED-flagged packet ever reaches default sound_with_flags,
        // it unpacks cleanly to the primary Opus payload and drops malformed RED frames.
        let red_bytes = Packet::pack_red(&[1, 2, 3], &[4, 5, 6, 7]).unwrap();
        let red_pkt = Packet { kind: media::KIND_SOUND, start: false, seq: 10, time_us: 1000, data: red_bytes };
        viewer.sound_with_flags(&red_pkt, media::FLAG_RED);
        let bad_red = Packet { kind: media::KIND_SOUND, start: false, seq: 11, time_us: 2000, data: vec![0xFF] };
        viewer.sound_with_flags(&bad_red, media::FLAG_RED);
        let plain = Packet { kind: media::KIND_SOUND, start: false, seq: 12, time_us: 3000, data: vec![8, 9] };
        viewer.sound_with_flags(&plain, 0);
        assert_eq!(viewer.0, vec![vec![4, 5, 6, 7], vec![8, 9]]);
    }

    #[test]
    fn loss_reporting_sends_single_lost_without_duplicate_and_only_keyframe_when_need_key() {
        use crate::host::{Accept, ClientInfo, Host, HostHandler, HostOptions, Link};
        const MODE: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };

        #[derive(Debug, PartialEq, Eq)]
        enum HostEvent {
            Keyframe,
            Lost(u32, u32),
        }

        struct LossHost {
            links: std::sync::mpsc::Sender<Link>,
            events: std::sync::mpsc::Sender<HostEvent>,
        }
        impl HostHandler for LossHost {
            fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
                let _ = self.links.send(link);
                Ok(Accept { mode: MODE, width: 640, height: 480, refresh: 60, colour: "bt709".into(), sdr_white: 0, peak: 0 })
            }
            fn keyframe(&mut self) {
                let _ = self.events.send(HostEvent::Keyframe);
            }
            fn lost(&mut self, first: u32, last: u32) {
                let _ = self.events.send(HostEvent::Lost(first, last));
            }
            fn input(&mut self, _: Event) {}
            fn left(&mut self) {}
        }

        struct LossClient {
            streams: std::sync::mpsc::Sender<()>,
            frames: std::sync::mpsc::Sender<Frame>,
        }
        impl Handler for LossClient {
            fn stream(&mut self, _: &StreamInfo) {
                let _ = self.streams.send(());
            }
            fn frame(&mut self, frame: &Frame, _: Option<i64>) {
                let _ = self.frames.send(frame.clone());
            }
            fn closed(&mut self, _: &str) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let (link_tx, link_rx) = std::sync::mpsc::channel();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let (stream_tx, stream_rx) = std::sync::mpsc::channel();
        let (frame_tx, frame_rx) = std::sync::mpsc::channel();

        let host = Host::start(
            HostOptions {
                listen: "127.0.0.1:0".parse().unwrap(),
                state: dir.path().join("host"),
                name: "loss-host".into(),
                os: "linux".into(),
                features: vec!["video".into(), "input".into()],
                pair: true,
                input_mode: InputMode::Legacy,
                test_drop_one_in: None,
                wan_relay: None,
            },
            LossHost { links: link_tx, events: ev_tx },
        )
        .unwrap();

        // Drop 1 in 3 received video datagrams: 200 B frames (1 data + 1 parity) survive intact,
        // while 12 KB frames lose >= 3 datagrams and trigger unrepairable loss.
        let client = Client::connect(
            Options {
                host: host.address.to_string(),
                state: dir.path().join("client"),
                name: "loss-client".into(),
                pair: true,
                display: Display { width: 640, height: 480, scale: 1.0, refresh: 60, placement: Default::default(), hdr: false, headroom: 0.0 },
                decoders: vec![MODE],
                input_mode: InputMode::Legacy,
                test_drop_one_in: Some(3),
                test_delay_lost_ms: None,
                cursor: false,
                unlock: None,
                attach_only: false,
                wan_relay: None, expect_fingerprint: None,
            },
            LossClient { streams: stream_tx, frames: frame_tx },
        )
        .unwrap();

        let link = link_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        stream_rx.recv_timeout(Duration::from_secs(3)).unwrap();

        // Case 1 (`need_key == true`): lose the initial keyframe (12 KB), then send a small P-frame.
        // Client must send ONLY Message::Keyframe (NEVER LostDatagram with first == 0!).
        assert!(link.send_frame(&vec![0xAA; 12_000], true, link.now_us()));
        assert!(link.send_frame(&[1, 2, 3, 4], false, link.now_us()));
        assert_eq!(ev_rx.recv_timeout(Duration::from_secs(3)).unwrap(), HostEvent::Keyframe);
        assert!(
            ev_rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "need_key must not also emit LostDatagram(first=0)"
        );

        // Deliver a small keyframe so `need_key` clears.
        assert!(link.send_frame(&[5, 6, 7, 8], true, link.now_us()));
        let kf = frame_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(kf.key);

        // Case 2 (`need_key == false`): lose a 12 KB P-frame, then send a small P-frame.
        // Client must emit ONLY ONE LostDatagram (NO duplicate Message::Lost on control stream!).
        assert!(link.send_frame(&vec![0xBB; 12_000], false, link.now_us()));
        assert!(link.send_frame(&[9, 10, 11, 12], false, link.now_us()));
        match ev_rx.recv_timeout(Duration::from_secs(3)).unwrap() {
            HostEvent::Lost(first, last) => assert!(first >= 1 && last >= first),
            other => panic!("expected single HostEvent::Lost, got {other:?}"),
        }
        assert!(
            ev_rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "single loss must not deliver duplicate Call::Lost from both datagram and control stream"
        );

        client.close();
        host.stop();
    }

    #[test]
    fn nack_rtt_eligibility_and_grace_bounds() {
        assert!(nack_eligible_for_rtt(0, 0));
        assert!(nack_eligible_for_rtt(500, 1_000));
        assert!(nack_eligible_for_rtt(26_000, 34_000));
        assert!(!nack_eligible_for_rtt(26_001, 26_001));
        assert!(!nack_eligible_for_rtt(20_000, 34_001));

        assert_eq!(nack_grace_for_rtt_us(0), Duration::from_millis(6));
        assert_eq!(nack_grace_for_rtt_us(1_000), Duration::from_millis(6));
        assert_eq!(nack_grace_for_rtt_us(12_000), Duration::from_millis(16));
        assert_eq!(nack_grace_for_rtt_us(20_000), Duration::from_millis(20));
        assert_eq!(nack_grace_for_rtt_us(40_000), Duration::from_millis(20));
    }

    #[test]
    fn live_quic_selective_fragment_nack_repairs_multi_fragment_burst() {
        use crate::host::{Accept, ClientInfo, Host, HostHandler, HostOptions, Link};
        const MODE: Mode = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };

        struct NackHost {
            links: std::sync::mpsc::Sender<Link>,
            loss_calls: Arc<AtomicU32>,
        }
        impl HostHandler for NackHost {
            fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
                let _ = self.links.send(link);
                Ok(Accept {
                    mode: MODE,
                    width: 1280,
                    height: 720,
                    refresh: 60,
                    colour: "bt709".into(),
                    sdr_white: 0,
                    peak: 0,
                })
            }
            fn keyframe(&mut self) {
                self.loss_calls.fetch_add(1, Ordering::Relaxed);
            }
            fn lost(&mut self, _: u32, _: u32) {
                self.loss_calls.fetch_add(1, Ordering::Relaxed);
            }
            fn input(&mut self, _: Event) {}
            fn left(&mut self) {}
        }

        struct NackClient {
            streams: std::sync::mpsc::Sender<()>,
            frames: std::sync::mpsc::Sender<Frame>,
        }
        impl Handler for NackClient {
            fn stream(&mut self, _: &StreamInfo) {
                let _ = self.streams.send(());
            }
            fn frame(&mut self, frame: &Frame, _: Option<i64>) {
                let _ = self.frames.send(frame.clone());
            }
            fn closed(&mut self, _: &str) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let (link_tx, link_rx) = std::sync::mpsc::channel();
        let (stream_tx, stream_rx) = std::sync::mpsc::channel();
        let (frame_tx, frame_rx) = std::sync::mpsc::channel();
        let loss_calls = Arc::new(AtomicU32::new(0));

        // Host drops 1 in 3 initial video datagrams so multi-fragment frames lose 2-5 data
        // fragments (unrepairable by single-group XOR parity), while HostFragmentRing caches
        // intact fragments and resends NACKed indices immediately over Lane::Urgent.
        let host = Host::start(
            HostOptions {
                listen: "127.0.0.1:0".parse().unwrap(),
                state: dir.path().join("host"),
                name: "nack-host".into(),
                os: "macos".into(),
                features: vec!["video".into(), "input".into()],
                pair: true,
                input_mode: InputMode::Legacy,
                test_drop_one_in: Some(3),
                wan_relay: None,
            },
            NackHost { links: link_tx, loss_calls: Arc::clone(&loss_calls) },
        )
        .unwrap();

        let client = Client::connect(
            Options {
                host: host.address.to_string(),
                state: dir.path().join("client"),
                name: "nack-client".into(),
                pair: true,
                display: Display {
                    width: 1280,
                    height: 720,
                    scale: 1.0,
                    refresh: 60,
                    placement: Default::default(),
                    hdr: false,
                    headroom: 0.0,
                },
                decoders: vec![MODE],
                input_mode: InputMode::Legacy,
                test_drop_one_in: None,
                test_delay_lost_ms: None,
                cursor: false,
                unlock: None,
                attach_only: false,
                wan_relay: None, expect_fingerprint: None,
            },
            NackClient { streams: stream_tx, frames: frame_tx },
        )
        .unwrap();

        assert!(client.host_has_frag_nack(), "host must advertise CAP_FRAG_NACK");
        let link = link_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        stream_rx.recv_timeout(Duration::from_secs(3)).unwrap();

        // Send a 7 KB keyframe (~6 data frags -> loses 2 frags in 1 group) and a 15 KB P-frame
        // (~13 data frags -> loses 4 frags), spaced 20 ms apart so each frame completes via
        // selective 1-RTT NACK well before the 100 ms REPEAT_AFTER fallback!
        let f0: Vec<u8> = (0..7_000usize).map(|i| ((i * 29 + 3) & 0xFF) as u8).collect();
        let f1: Vec<u8> = (0..15_000usize).map(|i| ((i * 43 + 11) & 0xFF) as u8).collect();

        let t0 = Instant::now();
        assert!(link.send_frame(&f0, true, link.now_us()));
        let got0 = frame_rx.recv_timeout(Duration::from_millis(80)).expect("keyframe repaired by NACK before REPEAT_AFTER");
        assert!(t0.elapsed() < Duration::from_millis(80), "NACK repair should beat 100 ms REPEAT_AFTER");
        assert_eq!(got0.number, 0);
        assert!(got0.key);
        assert_eq!(got0.data, f0);

        let t1 = Instant::now();
        assert!(link.send_frame(&f1, false, link.now_us()));
        let got1 = frame_rx.recv_timeout(Duration::from_millis(80)).expect("P-frame repaired by NACK before REPEAT_AFTER");
        assert!(t1.elapsed() < Duration::from_millis(80), "NACK repair should beat 100 ms REPEAT_AFTER");
        assert_eq!(got1.number, 1);
        assert!(!got1.key);
        assert_eq!(got1.data, f1);

        let wan = client.wan_stats();
        assert!(wan.nack_sent >= 2, "expected selective NACKs sent, got {wan:?}");
        assert!(wan.nack_repaired >= 4, "expected >= 4 fragments repaired via NACK, got {wan:?}");
        assert_eq!(client.stats().lost, 0);
        assert_eq!(loss_calls.load(Ordering::Relaxed), 0, "NACK should repair without triggering lost/keyframe");

        // Verify C FFI rm_client_wan_stats exposes the exact same NACK counters.
        let mut ffi_wan = ffi::RmWanStats::default();
        assert_eq!(unsafe { ffi::rm_client_wan_stats(&client, &mut ffi_wan) }, 1);
        assert_eq!(ffi_wan.nack_sent, wan.nack_sent);
        assert_eq!(ffi_wan.nack_repaired, wan.nack_repaired);

        client.close();
        host.stop();
    }

    #[test]
    fn nack_poll_deadline_not_postponed_by_next_frame_arrivals() {
        let t0 = Instant::now();
        let mut v = VideoReceiveState {
            r: Reassembler::new(),
            timings: PendingTimings::default(),
            started: true,
            need_key: false,
            missed: None,
            asked: None,
            freeze_start: None,
            lost_seq: 0,
            last_feedback_at: t0,
            fb_frames: 0,
            fb_prev_repaired: 0,
            fb_prev_lost: 0,
            fb_prev_reorder_saved: 0,
            host_has_lost_dgram: true,
            host_has_wan_feedback: true,
            host_has_frag_nack: true,
            last_delivered_or_lost: None,
            partial_frames: std::collections::BTreeSet::new(),
            nacked_frames: std::collections::BTreeMap::new(),
            nack_poll_at: None,
            o_delay: None,
        };
        v.r.reset(1);
        v.r.set_reorder_grace(Duration::from_millis(10));

        let d0 = remoteman_proto::video::fragment(&vec![0xA5; 4_000], true, false, 1, 0, 1_000, 1156);
        let d1 = remoteman_proto::video::fragment(&vec![0x5A; 6_000], false, false, 1, 1, 2_000, 1156);
        assert!(d0.len() >= 4);
        assert!(d1.len() >= 5);

        // Deliver Frame 0 without its tail fragment at t0 -> schedules poll at t0 + 3 ms.
        for pkt in &d0[..d0.len() - 1] {
            v.note_incoming_partial(pkt);
            let out = v.r.push_at(pkt, t0).unwrap();
            assert!(out.frames.is_empty());
            let nacks = v.collect_and_schedule_nacks(t0, false);
            assert!(nacks.is_empty());
        }
        let initial_deadline = t0 + Duration::from_millis(3);
        assert_eq!(v.nack_poll_at, Some(initial_deadline));

        // Continuous Frame 1 fragment arrivals every 500 us (< 2 ms) must NOT push back
        // Frame 0's `nack_poll_at` deadline.
        for (i, pkt) in d1[..3].iter().enumerate() {
            let now = t0 + Duration::from_micros(((i as u64) + 1) * 500);
            v.note_incoming_partial(pkt);
            let out = v.r.push_at(pkt, now).unwrap();
            assert!(out.frames.is_empty());
            let nacks = v.collect_and_schedule_nacks(now, false);
            assert!(nacks.is_empty());
            assert_eq!(
                v.nack_poll_at,
                Some(initial_deadline),
                "Frame 1 arrival {i} must not postpone Frame 0's nack_poll_at"
            );
        }

        // When the preserved deadline fires at t0 + 3 ms, Frame 0's missing tail fragment is NACKed.
        let nacks = v.collect_and_schedule_nacks(initial_deadline, true);
        assert_eq!(nacks.len(), 1);
        assert_eq!(nacks[0].frame, 0);
        assert_eq!(nacks[0].base_index, (d0.len() - 1) as u16);
        assert_eq!(nacks[0].missing_mask, 1);
        assert!(v.nacked_frames.contains_key(&0));
        assert_eq!(v.nack_poll_at, Some(initial_deadline + Duration::from_millis(3)));
    }

    #[test]
    fn rename_host_moves_handles_missing_same_and_replaces_stale() {
        let dir = tempfile::tempdir().unwrap();
        let fp_old = "a".repeat(64);
        let fp_stale = "b".repeat(64);

        // Missing old host returns Ok(false).
        assert!(!rename_host(dir.path(), "missing:7791", "new:7791").unwrap());

        // Move existing pin to new address.
        pin_host(dir.path(), "mini:7791", &fp_old).unwrap();
        assert!(knows_host(dir.path(), "mini:7791"));
        assert!(rename_host(dir.path(), "mini:7791", "10.0.0.9:7791").unwrap());
        assert!(!knows_host(dir.path(), "mini:7791"));
        assert!(knows_host(dir.path(), "10.0.0.9:7791"));
        assert_eq!(std::fs::read_to_string(known_host(dir.path(), "10.0.0.9:7791")).unwrap(), fp_old);

        // Same address preserves pin and returns Ok(true).
        assert!(rename_host(dir.path(), "10.0.0.9:7791", "10.0.0.9:7791").unwrap());
        assert!(knows_host(dir.path(), "10.0.0.9:7791"));

        // Moving onto an existing stale pin replaces it.
        pin_host(dir.path(), "stale.local:7791", &fp_stale).unwrap();
        assert!(rename_host(dir.path(), "10.0.0.9:7791", "stale.local:7791").unwrap());
        assert!(!knows_host(dir.path(), "10.0.0.9:7791"));
        assert_eq!(std::fs::read_to_string(known_host(dir.path(), "stale.local:7791")).unwrap(), fp_old);
    }

    #[test]
    fn pin_host_validates_and_normalizes_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        assert!(pin_host(dir.path(), "h:7791", "").is_err());
        assert!(pin_host(dir.path(), "h:7791", "not-hex").is_err());
        assert!(pin_host(dir.path(), "h:7791", &"a".repeat(63)).is_err());
        assert!(!knows_host(dir.path(), "h:7791"));
        assert_eq!(host_pin(dir.path(), "h:7791"), None);

        let upper = format!("  {}  ", "AbCdEf01".repeat(8));
        pin_host(dir.path(), "h:7791", &upper).unwrap();
        assert!(knows_host(dir.path(), "h:7791"));
        assert_eq!(host_pin(dir.path(), "h:7791"), Some("abcdef01".repeat(8)));
        assert_eq!(
            std::fs::read_to_string(known_host(dir.path(), "h:7791")).unwrap(),
            "abcdef01".repeat(8)
        );
    }
}
