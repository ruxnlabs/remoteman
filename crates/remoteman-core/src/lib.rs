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
pub mod host;
mod input_preview;
pub use input_preview::InputMode;
mod join;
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

use std::net::ToSocketAddrs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
pub use remoteman_proto::control::{Chroma, Codec, Display, Mode, Placement, Side};
pub use remoteman_proto::input::{Button, Event, PenPhase, TouchPhase};
pub use remoteman_proto::keys;
pub use remoteman_proto::{PORT, PROTO};
use remoteman_proto::video::{CursorAt, KIND_CURSOR, KIND_FRAME_TIMING, KIND_VIDEO, Reassembler};
pub use blob::{BlobEvent, BlobSender};
pub use remoteman_proto::control::Message;
pub use remoteman_proto::media::{self, Packet};
pub use remoteman_proto::video::{Frame, FrameTiming};
use remoteman_transport::{Connection, Endpoint, Expect, Identity, read_message, write_message};
pub use remoteman_transport::{WanRelay, parse_fingerprint};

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
    /// Optional blind WAN relay (`remoteman-relay`) to route through instead of direct UDP.
    pub wan_relay: Option<WanRelay>,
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
    /// Controller vibration feedback (large/small motor 0–255) from the host for `pad` (0–3).
    fn rumble(&mut self, _pad: u8, _large: u8, _small: u8) {}
    /// A blob from the host (what was copied there, a file): opened, its content, closed.
    fn blob(&mut self, _event: &BlobEvent) {}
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

#[derive(Default)]
struct Counters {
    lost: AtomicU32,
    requests: AtomicU32,
    rtt: AtomicU32,
    last_pong: std::sync::Mutex<Option<(Instant, u32)>>,
    repaired: AtomicU32,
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

/// Sends camera frames on a client's connection, from any thread: as [`Client::send_camera`].
/// Sending after the client has closed does nothing.
#[derive(Clone)]
pub struct CameraSender(Connection, Arc<std::sync::Mutex<(u16, u32)>>);

impl CameraSender {
    pub fn send(&self, data: &[u8], key: bool, time_us: u64) {
        send_camera(&self.0, &self.1, data, key, time_us);
    }
}

fn send_camera(conn: &Connection, camera: &std::sync::Mutex<(u16, u32)>, data: &[u8], key: bool, time_us: u64) {
    let Some(max) = conn.max_datagram_size() else { return };
    let (epoch, number) = {
        let mut camera = camera.lock().unwrap();
        let now = *camera;
        camera.1 = camera.1.wrapping_add(1);
        now
    };
    for d in remoteman_proto::video::fragment_as(media::KIND_CAMERA, data, key, false, epoch, number, time_us, max) {
        let _ = conn.send_datagram(d.into());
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
    pointer_seq: [u32; 2],
    cum_dx_q8: [i64; 2],
    cum_dy_q8: [i64; 2],
    pad_seq: [u32; 4],
    /// Last `(flags, buttons)` sent per pad: changes go over the reliable input stream so
    /// discrete button presses/releases and unplug events are never lost.
    pad_discrete: [Option<(u8, u16)>; 4],
}

pub struct Client {
    runtime: Option<tokio::runtime::Runtime>,
    /// For starting work from any thread, the core's own callbacks included.
    tasks: tokio::runtime::Handle,
    control: tokio::sync::mpsc::Sender<Message>,
    /// The camera: how many times it was switched on, and the next frame's number.
    camera: Arc<std::sync::Mutex<(u16, u32)>>,
    conn: Connection,
    _endpoint: Endpoint,
    input: tokio::sync::mpsc::UnboundedSender<Event>,
    input_dgram: std::sync::Mutex<InputDatagramSender>,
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
    rumble_cb: Arc<std::sync::Mutex<Option<Box<dyn FnMut(u8, u8, u8) + Send>>>>,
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
        let addrs = if o.wan_relay.is_none() {
            // Every address the name has, not only the first: a `.local` name lists IPv6 link-local
            // and VPN addresses before the LAN one, and the hosts listen on IPv4.
            let list = remoteman_transport::connect_order(o.host.to_socket_addrs().with_context(|| format!("look up {}", o.host))?);
            anyhow::ensure!(!list.is_empty(), "no such host");
            list
        } else {
            Vec::new()
        };
        let identity = match given.identity {
            Some((cert, key)) => Identity::from_der(cert, key).context("the identity given")?,
            None => Identity::load_or_create(&o.state.join("client"))?,
        };
        let known = known_host(&o.state, &o.host);
        let expected = given.expect.map(|fp| fp.trim().to_ascii_lowercase());
        let expect = match (&expected, std::fs::read_to_string(&known)) {
            // Given: that host and no other, whatever is kept for the address or `pair` says.
            (Some(fp), _) => Expect::Fingerprint(fp.clone()),
            (None, Ok(fp)) => Expect::Fingerprint(fp.trim().to_owned()),
            (None, Err(e)) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            // A pairing hello can go to an unpinned host. An unlock hello may only
            // follow verification against an explicitly supplied or stored fingerprint.
            (None, Err(_)) if o.pair && o.unlock.as_deref().unwrap_or("").is_empty() => Expect::Anyone,
            (None, Err(_)) => bail!("{} isn't paired yet", o.host),
        };
        let pairing = matches!(expect, Expect::Anyone);
        let o_drop = o.test_drop_one_in.filter(|n| *n > 1);
        let o_delay = o.test_delay_lost_ms.filter(|ms| *ms > 0);
        handler.stage(Stage::Handshake);
        let connect_res = match o.wan_relay {
            Some(wan_relay) => {
                let fp_hex = match &expect {
                    Expect::Fingerprint(fp) => fp.clone(),
                    Expect::Anyone => bail!("connecting via WAN relay requires the host's fingerprint"),
                };
                let host_fp = parse_fingerprint(&fp_hex)?;
                remoteman_transport::connect_via_relay(wan_relay, host_fp, &identity, expect).await
            }
            None => remoteman_transport::connect_any(&addrs, &identity, expect).await,
        };
        let (endpoint, conn, fingerprint) = connect_res.map_err(|e| match &expected {
            Some(fp) if format!("{e:#}").contains("isn't the host that was paired") => anyhow::anyhow!("{} isn't the host that was expected: its certificate's fingerprint isn't {fp}", o.host),
            _ => e,
        })?;
        let clock = Instant::now();
        let now_us = move || clock.elapsed().as_micros() as u64;
        handler.stage(Stage::Hello);
        let (mut send, mut recv) = conn.open_bi().await?;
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
        let offered = |name| host_features.iter().any(|f| f == name);
        let preview_enabled = input_preview && offered(input_preview::FEATURE);
        let motion_feedback = preview_enabled && cursor_motion && offered(input_preview::CURSOR_MOTION);
        let absolute_preview = motion_feedback && cursor_absolute && offered(input_preview::CURSOR_ABSOLUTE);
        let combined_buttons = absolute_preview && offered(input_preview::BUTTON_AT);
        let click_feedback = motion_feedback && cursor_click && offered(input_preview::CURSOR_CLICK);
        // The host sends its hello after accepting this device. A cancelled pairing
        // leaves no pin, and concurrent confirmations cannot replace an existing one.
        if pairing {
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
        let rumble_cb: Arc<std::sync::Mutex<Option<Box<dyn FnMut(u8, u8, u8) + Send>>>> = Arc::new(std::sync::Mutex::new(None));
        let rumbles = rumble_cb.clone();
        let counters = Arc::new(Counters::default());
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
        let (blob_tx, mut blob_rx) = tokio::sync::mpsc::channel::<BlobEvent>(16);
        let blob_conn = conn.clone();
        tokio::spawn(async move {
            let mut id = 0u32;
            while let Ok(mut stream) = blob_conn.accept_uni().await {
                id = id.wrapping_add(1);
                let (tx, id) = (blob_tx.clone(), id);
                tokio::spawn(async move {
                    let mut kind = [0u8; 1];
                    if stream.read_exact(&mut kind).await.is_err() || kind[0] < media::BLOB_FIRST {
                        return;
                    }
                    blob::receive(stream, kind[0], id, move |event| {
                        let tx = tx.clone();
                        async move { tx.send(event).await.is_ok() }
                    })
                    .await;
                });
            }
        });
        // Input out.
        let (input, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
        let input_conn = conn.clone();
        tokio::spawn(async move {
            let Ok(mut stream) = input_conn.open_uni().await else { return };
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
        // Video in.
        let video = conn.clone();
        let c = counters.clone();
        tokio::spawn(async move {
            let mut r = Reassembler::new();
            let mut timings = PendingTimings::default();
            // What the next frame handed on must be: a keyframe at the start, and after a loss a
            // keyframe or a recovery point. `Some(first)`: frames from `first` on were missed.
            let (mut started, mut need_key, mut missed) = (false, true, None::<u32>);
            let mut asked = None::<Instant>;
            let mut dropped = 0u32;
            // Datagrams that came ahead of the `stream` message they belong to (the two travel
            // apart and may arrive in either order): kept until it has come. Without this the
            // first frames of a picture, its keyframe among them, are thrown away, and on a
            // desktop where nothing moves no other frame follows.
            // The second display's picture: put together apart, and mended more simply (a
            // keyframe is asked for after any loss).
            let mut second = Reassembler::of(remoteman_proto::video::KIND_VIDEO2);
            let (mut started2, mut need_key2, mut asked2) = (false, true, None::<Instant>);
            let mut early = std::collections::VecDeque::new();
            // The same for the second display's picture, whose first frame is as likely to
            // be its only one.
            let mut early2 = std::collections::VecDeque::new();
            let mut replay = std::collections::VecDeque::new();
            let mut cursor_feedback = cursor_feedback::Receiver::default();
            let reason = loop {
                // Kept datagrams go first, in the order they came.
                let d = if let Some(d) = replay.pop_front() {
                    d
                } else {
                tokio::select! {
                    biased;
                    Some(reason) = closed_rx.recv() => break reason,
                    Some(m) = epoch_rx.recv() => match m {
                        FromHost::Stream(info) => {
                            r.reset(info.epoch);
                            (started, need_key, missed) = (true, true, None);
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
                            handler.stream2(&info);
                            replay.extend(early2.drain(..));
                            continue;
                        }
                        FromHost::Cursor(shape) => {
                            handler.cursor_shape(&shape);
                            continue;
                        }
                        FromHost::Message(m) => {
                            if let Message::CursorClick { epoch, click, motion, x, y, .. } = &m
                                && (!click_feedback || !started || *epoch != r.epoch() || *click == 0
                                    || click < motion || (click == motion && !combined_buttons)
                                    || !(0.0..1.0).contains(x) || !(0.0..1.0).contains(y)) {
                                continue;
                            }
                            handler.message(&m);
                            continue;
                        }
                    },
                    Some(event) = blob_rx.recv() => {
                        handler.blob(&event);
                        continue;
                    }
                    d = video.read_datagram() => match d {
                        Ok(d) => d,
                        Err(e) => break e.to_string(),
                    },
                }
                };
                {
                    {
                        if d.first() == Some(&KIND_FRAME_TIMING) {
                            timings.receive(&d);
                            continue;
                        }
                        // A picture's datagram for a stream this side hasn't heard of yet (none
                        // at all, or a newer one than the one it knows): kept for when it has.
                        let ahead = matches!(d.first(), Some(&KIND_VIDEO | &remoteman_proto::video::KIND_PARITY)) && (!started || d.get(2..4).is_some_and(|e| { let e = u16::from_le_bytes([e[0], e[1]]); e != r.epoch() && e.wrapping_sub(r.epoch()) < 0x8000 }));
                        if ahead {
                            // (A few megabytes at most: older ones give way.)
                            if early.len() >= 4096 {
                                early.pop_front();
                            }
                            early.push_back(d);
                            continue;
                        }
                        let ahead2 = d.first() == Some(&remoteman_proto::video::KIND_VIDEO2) && (!started2 || d.get(2..4).is_some_and(|e| { let e = u16::from_le_bytes([e[0], e[1]]); e != second.epoch() && e.wrapping_sub(second.epoch()) < 0x8000 }));
                        if ahead2 {
                            if early2.len() >= 4096 {
                                early2.pop_front();
                            }
                            early2.push_back(d);
                            continue;
                        }
                        if d.first() == Some(&KIND_CURSOR) {
                            if let Some((c, motion)) = cursor_feedback.receive(&d, started.then_some(r.epoch())) {
                                handler.cursor_at_motion(c.x, c.y, c.visible, motion);
                            }
                            continue;
                        }
                        if !started {
                            continue;
                        }
                        match d.first() {
                            Some(&KIND_VIDEO | &remoteman_proto::video::KIND_PARITY) => {}
                            Some(&remoteman_proto::video::KIND_VIDEO2) => {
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
                                if let Ok(p) = Packet::parse(&d) {
                                    handler.sound(&p);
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
                            if dropped % n == 0 {
                                continue;
                            }
                        }
                        let frame = match r.push(&d) {
                            Ok(Some(f)) => f,
                            Ok(None) => continue,
                            Err(e) => break format!("bad video datagram: {e}"),
                        };
                        c.repaired.store(r.repaired() as u32, Ordering::Relaxed);
                        if let Some((first, last)) = r.take_lost() {
                            c.lost.fetch_add(last - first + 1, Ordering::Relaxed);
                            // Keep the earliest loss not yet recovered from.
                            missed = Some(missed.map_or(first, |m: u32| m.min(first)));
                            asked = None;
                        }
                        let usable = frame.key || (frame.recovery && !need_key);
                        if (need_key || missed.is_some()) && !usable {
                            // Later frames lean on what was missed. Tell the host (again, if it
                            // has had time to answer and hasn't).
                            if asked.is_none_or(|t| t.elapsed() > Duration::from_millis(40)) {
                                let m = match missed {
                                    Some(first) if !need_key => Message::Lost { first, last: frame.number, epoch: Some(r.epoch()) },
                                    _ => Message::Keyframe,
                                };
                                let sent = match o_delay {
                                    Some(ms) => {
                                        let late = ctl_tx.clone();
                                        tokio::spawn(async move {
                                            tokio::time::sleep(Duration::from_millis(ms as u64)).await;
                                            let _ = late.send(m).await;
                                        });
                                        true
                                    }
                                    None => ctl_tx.try_send(m).is_ok(),
                                };
                                if sent {
                                    c.requests.fetch_add(1, Ordering::Relaxed);
                                    asked = Some(Instant::now());
                                }
                            }
                            continue;
                        }
                        (need_key, missed) = (false, None);
                        let sample = *clock_rx.borrow();
                        let age = sample.map(|(offset, _)| now_us() as i64 + offset - frame.capture_us as i64);
                        let timing = timings.take(&frame);
                        handler.frame_with_timing(&frame, age, timing.as_ref(), sample.map(|(_, rtt)| rtt));
                    }
                }
            };
            handler.closed(&reason);
        });

        Ok(Self {
            runtime: None,
            tasks: tokio::runtime::Handle::current(),
            control,
            camera: Arc::new(std::sync::Mutex::new((0, 0))),
            conn,
            _endpoint: endpoint,
            input,
            input_dgram: std::sync::Mutex::new(InputDatagramSender::default()),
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
        if let Message::Camera { on: true, .. } = &message {
            // A camera switched on starts its frames from 0 in a new epoch.
            let mut camera = self.camera.lock().unwrap();
            *camera = (camera.0.wrapping_add(1), 0);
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
    /// Never blocks: fragments the network can't take are dropped, and the host asks for a
    /// keyframe ([`Handler::message`] with `Message::CameraKeyframe`).
    pub fn send_camera(&self, data: &[u8], key: bool, time_us: u64) {
        send_camera(&self.conn, &self.camera, data, key, time_us);
    }

    /// For sending this device's camera from the thread that encodes it.
    pub fn camera_sender(&self) -> CameraSender {
        CameraSender(self.conn.clone(), self.camera.clone())
    }

    /// Start sending a blob (`media::BLOB_CLIPBOARD` or `media::BLOB_FILE`) with this JSON
    /// header; write its content to what comes back.
    pub fn open_blob(&self, kind: u8, header: String) -> BlobSender {
        let (sender, rx) = BlobSender::pair();
        self.tasks.spawn(blob::send(self.conn.clone(), kind, header, rx));
        sender
    }

    /// Whether the host takes pen events: it lists `pen` in its features. A client without
    /// that sends touch or mouse instead.
    pub fn host_has_pen(&self) -> bool {
        self.host_features.iter().any(|f| f == "pen")
    }

    /// Whether the host takes game controller states: it lists `gamepad` in its features.
    pub fn host_has_gamepad(&self) -> bool {
        self.host_features.iter().any(|f| f == "gamepad")
    }

    /// Whether the host accepts low-latency QUIC input datagrams (`media::KIND_INPUT`).
    pub fn host_has_input_datagrams(&self) -> bool {
        self.host_features.iter().any(|f| f == "input_datagram")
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
        if self.host_has_input_datagrams() {
            match event {
                Event::Display(d) => st.display = d,
                // In preview mode the delta and the following click must share
                // one sequence, even across a lost movement and a reversal.
                Event::PointerBy { dx, dy } if !self.preview_enabled => {
                    // A capture boundary has no displacement. It must precede
                    // the first button on the reliable stream.
                    if dx == 0.0 && dy == 0.0 && self.host_features.iter().any(|f| f == input_preview::RELATIVE_START) {
                        return self.enqueue(&mut st, event, false);
                    }
                    let idx = st.display as usize;
                    if idx < st.pointer_seq.len() {
                        let dx_q8 = (dx as f64 * 256.0).round() as i64;
                        let dy_q8 = (dy as f64 * 256.0).round() as i64;
                        if dx_q8 == 0 && dy_q8 == 0 {
                            return 0;
                        }
                        st.cum_dx_q8[idx] = st.cum_dx_q8[idx].wrapping_add(dx_q8);
                        st.cum_dy_q8[idx] = st.cum_dy_q8[idx].wrapping_add(dy_q8);
                        st.pointer_seq[idx] = st.pointer_seq[idx].wrapping_add(1);
                        let dg = media::InputDatagram::PointerBy {
                            display: st.display,
                            seq: st.pointer_seq[idx],
                            cum_dx_q8: st.cum_dx_q8[idx],
                            cum_dy_q8: st.cum_dy_q8[idx],
                        };
                        if self.conn.send_datagram(dg.write().into()).is_ok() {
                            return 0;
                        }
                    }
                }
                Event::Gamepad { pad, flags, buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } => {
                    let idx = pad as usize;
                    if idx < st.pad_seq.len() && st.pad_discrete[idx].replace((flags, buttons)) == Some((flags, buttons)) {
                        st.pad_seq[idx] = st.pad_seq[idx].wrapping_add(1);
                        let dg = media::InputDatagram::Gamepad {
                            pad, flags, seq: st.pad_seq[idx], buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y,
                        };
                        if self.conn.send_datagram(dg.write().into()).is_ok() {
                            return 0;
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
        let (at, us) = (*self.counters.last_pong.lock().unwrap())?;
        (at.elapsed() < Duration::from_secs(3)).then_some(us)
    }

    pub fn stats(&self) -> Stats {
        Stats {
            lost: self.counters.lost.load(Ordering::Relaxed),
            keyframe_requests: self.counters.requests.load(Ordering::Relaxed),
            round_trip_us: self.counters.rtt.load(Ordering::Relaxed),
            repaired: self.counters.repaired.load(Ordering::Relaxed),
        }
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
