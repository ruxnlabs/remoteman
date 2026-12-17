//! The host role of the remoteman core. It owns the listening port and the connection: trust
//! and pairing, the hello, cutting video into datagrams, the cursor channel, the clock, and
//! reading input. The host program around it (the Linux agent, the Mac host) makes the display,
//! captures and encodes, and puts input into its desktop.
//!
//! One client at a time: a new one takes the place of the old.

mod input;
pub use input::InputBackend;
use input::{Delivery, Fence, Input, Work, Worker};

use std::net::SocketAddr;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use remoteman_proto::control::{Message, encode_bytes};
use remoteman_proto::input::{Button, Event};
use remoteman_proto::media::{self, Packet};
use remoteman_proto::video::{CursorAt, FrameTiming, Reassembler, fragment};
use remoteman_transport::{Connection, Identity, RecvStream, Trust, WanRelay, listen_with_relay, peer_fingerprint, read_message, write_message};

use crate::blob::{self, BlobEvent, BlobSender, Chunk};
pub use crate::permissions::{ConnectionEvent, Permissions};
pub use crate::join::SecondDevice;
use crate::join::{self, Lead, LeadEnd, LeadSlot};
use crate::permissions::{ConnectionLog, PermissionStore};
use crate::second_factor::{self, Check, SecondFactorStore};
use crate::rate::RateController;
use crate::{CursorShape, Display, InputMode, Mode, input_preview};

/// Optional host features for combined motion/button injection and relative capture.
pub const BUTTON_AT: &str = input_preview::BUTTON_AT;
pub const RELATIVE_START: &str = input_preview::RELATIVE_START;

/// Input extensions agreed with this particular client, including when a
/// session is handed to another desktop without a new network handshake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputConfig {
    pub input_mode: InputMode,
    pub absolute_motion: bool,
    pub button_at: bool,
    pub pointer_curve: bool,
    pub click_feedback: bool,
}

pub struct HostOptions {
    /// Highest input extension supported by the host handler.
    pub input_mode: InputMode,
    /// Where to listen, e.g. `0.0.0.0:7791`.
    pub listen: SocketAddr,
    /// Where this host's identity and its list of trusted devices are kept.
    pub state: PathBuf,
    /// This computer's name, shown on clients.
    pub name: String,
    /// `linux`, `macos`, ...
    pub os: String,
    /// What this host can do, for clients to offer: `video`, `input`, `cursor`, ...
    pub features: Vec<String>,
    /// Let the next unknown device in, and remember it.
    pub pair: bool,
    /// For tests: throw away one video datagram in this many before sending, as a lossy
    /// network would.
    pub test_drop_one_in: Option<u32>,
    /// Optional blind WAN relay (`remoteman-relay`) to register with alongside direct listening.
    pub wan_relay: Option<WanRelay>,
}

/// A client that has said hello.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClientInfo {
    pub name: String,
    /// The fingerprint of its certificate.
    pub fingerprint: String,
    pub display: Display,
    /// What it decodes in hardware, most preferred first.
    pub decoders: Vec<Mode>,
    /// It draws the cursor itself: leave the cursor out of the picture and report it through
    /// [`Link::cursor_shape`] and [`Link::cursor_at`].
    pub cursor: bool,
    /// The password it sent to unlock a locked host with, if it sent one. Never logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlock: Option<String>,
    /// It asked to be let in only into a session that is already running.
    #[serde(default)]
    pub attach_only: bool,
    /// Set by the daemon, never by the device: it logged in on this computer's own login
    /// screen (Plasma Login's), so the session it is handed opened on the computer's
    /// monitors, unlocked. It is treated as unlocked for the device: the monitors go off
    /// while it is here and the session is locked when it leaves.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logged_in_here: bool,
    /// Linux daemon to agent only. Also signals support for timed frames over IPC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_clock_us: Option<u64>,
}

/// What [`Host::second_factor`] says when it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecondFactorStatus {
    /// Devices told "don't ask again" and not yet expired.
    pub remembered: usize,
}

/// What the owner needs to put the second factor into an authenticator app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondFactorSetup {
    /// Base32.
    pub secret: String,
    /// The secret in groups of four, for typing in.
    pub grouped: String,
    /// `otpauth://totp/remoteman:<name>?secret=...&issuer=remoteman`, for a QR code or a link.
    pub uri: String,
}

/// What the host will send, in answer to a client's hello.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Accept {
    pub mode: Mode,
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    /// `bt709` or `bt2020-pq`.
    pub colour: String,
    /// With `bt2020-pq`: where SDR white sits in the signal and the brightest this display
    /// may go, in nits (0: left out, which a client reads as 203 and 1000).
    pub sdr_white: u32,
    pub peak: u32,
}

/// Cursor position sampled around an accepted button down, as primary display fractions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClickSample {
    pub before: Option<[f32; 2]>,
    pub after: [f32; 2],
}

/// Host-local timestamps for one delivered mouse or physical key event. All three
/// are ticks of the handler's clock. No client time, input values or key codes.
#[derive(Clone, Copy, Debug)]
pub struct InputStamp {
    pub kind: &'static str,
    pub route: &'static str,
    /// Ordered stream position, or zero on a legacy transport.
    pub seq: u64,
    /// Return from the QUIC read that completed the event (shared by a batch).
    pub recv: i64,
    /// After parsing, permission and order checks, just before sending the call.
    pub queued: i64,
    /// Return from the consuming thread's receive, before dispatch.
    pub dequeued: i64,
}

/// The host program's side. After querying input policy and clock at startup, all calls come from
/// one thread, one at a time, and may block.
pub trait HostHandler: Send + 'static {
    /// A trusted client said hello. Make its display and start the picture, sending frames
    /// through `link`; say what they are, or refuse with a reason the client is shown.
    fn connected(&mut self, client: &ClientInfo, link: Link) -> Result<Accept, String>;
    /// Called once after each successful connected(). Return a session-local
    /// backend to take over all input callbacks on a dedicated thread.
    /// None keeps input on this handler's thread.
    fn input_backend(&mut self) -> Option<Box<dyn InputBackend>> { None }
    /// Supervised input belongs to the lead alone. Withdrawing it requires
    /// a new connection to resume. Its asynchronous device cannot supply
    /// synchronous cursor click samples.
    fn supervised_input(&self) -> bool { false }
    /// The client lost a frame: make the next one a keyframe.
    fn keyframe(&mut self);
    /// The client missed frames from `first` on (counting the frames sent to it from 0). A host
    /// whose encoder can drop its references to them answers with a frame that leans on none
    /// of them, sent with [`Link::send_recovery_frame`]; the others send a keyframe, which is
    /// what this does unless overridden.
    fn lost(&mut self, first: u32, last: u32) {
        let _ = (first, last);
        self.keyframe();
    }
    /// What the host encodes at when the client has set no ceiling, in bits a second. A host that
    /// follows the network (see [`Self::bitrate`]) says it here; 0 (the default) means it
    /// doesn't, and nothing below is ever called.
    fn default_bitrate(&mut self) -> u32 {
        0
    }
    /// The picture should be encoded at this many bits a second from now on: the core lowers it
    /// when the client reports loss and raises it again after a clean stretch, never above the
    /// ceiling (what the client set with `configure`, or [`Self::default_bitrate`]); see
    /// docs/PROTOCOL.md, "Settings". Change the encoder's rate live, with no keyframe. A ceiling
    /// the client sets is applied by the host itself through [`Self::message`], as before; this
    /// is called only for the steps below it. The core tells the client with `status`.
    fn bitrate(&mut self, bits_per_second: u32) {
        let _ = bits_per_second;
    }
    /// The client's input, in order.
    fn input(&mut self, event: Event);
    /// Permission was withdrawn. Release this key or button if still held.
    fn release_input(&mut self, _up: Event) {}
    /// Optional diagnostic clock, queried once at host startup. The returned function
    /// must be cheap and comparable across the readers and the handler thread.
    fn input_clock(&self) -> Option<fn() -> i64> { None }
    /// Bracket one measured input callback, excluding feedback and cursor wake.
    fn begin_input(&mut self, _stamp: InputStamp) {}
    fn end_input(&mut self) {}
    /// Dispatch one button down and sample the cursor before the next input.
    /// Only probe before injection if the host explicitly requested it.
    fn click(&mut self, button: Button, _probe: bool) -> Option<ClickSample> {
        self.input(Event::Button { button, down: true });
        None
    }
    /// Dispatch the move and button transition together. Only a down requesting
    /// a receipt gets Some(probe), where probe also asks for the prior position.
    fn button_at(&mut self, x: f32, y: f32, button: Button, down: bool, receipt: Option<bool>) -> Option<ClickSample> {
        let _ = receipt;
        self.input(Event::ButtonAt { x, y, button, down });
        None
    }
    /// Wake the OS cursor sampler after input and publication of any motion number.
    fn pointer_moved(&mut self) {}
    /// One of the feature messages from the client (`sound`, `mic`, `camera`, `configure`,
    /// `clipboard`, `file_result`): see docs/PROTOCOL.md, "Features". A host that lists a
    /// feature in its hello acts on that feature's messages; the rest it leaves alone.
    fn message(&mut self, _message: &Message) {}
    /// One packet of the client's microphone, as it arrives (after `Message::Mic { on: true }`).
    fn mic(&mut self, _packet: &Packet) {}
    /// One whole frame of the client's camera, in order (after `Message::Camera { on: true }`).
    /// After a loss the core asks the client for a keyframe and holds frames back until it
    /// comes, so every frame handed over is decodable.
    fn camera(&mut self, _frame: &remoteman_proto::video::Frame) {}
    /// A blob from the client (what was copied on it, a file): opened, its content, closed.
    /// Blobs still open when the client goes are over, with no `Close`.
    fn blob(&mut self, _event: &BlobEvent) {}
    /// The client is gone (or was replaced): stop the picture and take the display away.
    fn left(&mut self);
    /// Something the host's owner may want to be told of: a device `paired`, `connected` or
    /// was `refused` (see [`Host::connections`]). Called on the handler's thread, in turn with
    /// everything else, so the core never waits for it; keep it short anyway.
    fn notice(&mut self, _event: &ConnectionEvent) {}
    /// Whether `joining_fingerprint` may join an active session owned by `lead_fingerprint`
    /// when `second_device` is `watch` or `control`. Single-user hosts allow all trusted devices;
    /// multi-user daemons override this to prevent cross-user session peeking or control.
    fn may_join(&mut self, _lead_fingerprint: &str, _joining_fingerprint: &str) -> bool {
        true
    }
}

/// One encoded frame on its way to the client.
pub struct Frame {
    pub data: Vec<u8>,
    pub key: bool,
    pub recovery: bool,
    pub capture_us: u64,
    /// The encoder call on the same clock as capture, if measured.
    pub encode_us: Option<Range<u64>>,
}

/// What a [`Link`] carries besides the cursor.
pub enum Out {
    Frame(Frame),
    /// The picture starts afresh as this (see [`Link::restart`]).
    Restart(Accept),
    /// The same, of the session's second display (see [`Link::second`]).
    Second(Box<Out>),
}

/// What a [`Link`] carries that isn't the picture.
pub enum CursorMsg {
    Shape(CursorShape),
    At { x: f32, y: f32, visible: bool, motion: Option<u64>, sampled_epoch: Option<u16> },
    MotionRefused,
    /// A feature message for the client.
    Message(Message),
    /// One packet of the desktop's sound.
    Sound(Packet),
    /// Virtual controller vibration back to the client (pad, large motor, small motor).
    Rumble(u8, u8, u8),
    /// A blob for the client: its kind, its header, and where its content comes from.
    Blob { kind: u8, header: String, content: tokio::sync::mpsc::Receiver<Chunk> },
}

/// The far end of a [`Link`] made with [`Link::pipe`]: what the host program sent, to be
/// carried on to wherever the client really is. Each half is read from a thread of its own.
pub struct LinkEnd {
    pub frames: tokio::sync::mpsc::Receiver<Out>,
    pub cursor: tokio::sync::mpsc::UnboundedReceiver<CursorMsg>,
}

/// Serializes desktop mixer operations away from the session's input and video callbacks.
/// A viewer waits for the readback before sending another edit. Never queue a drag's history.
#[derive(Default)]
pub struct OutputMixer {
    requests: Option<mpsc::SyncSender<(Link, u32, Option<u16>, Option<bool>)>>,
}

impl OutputMixer {
    pub fn request(&mut self, link: &Link, id: u32, level: Option<u16>, muted: Option<bool>,
                   mix: fn(Option<u16>, Option<bool>) -> Result<(u16, bool)>) {
        if self.requests.is_none() {
            let (tx, rx) = mpsc::sync_channel::<(Link, u32, Option<u16>, Option<bool>)>(1);
            if std::thread::Builder::new().name("output-mixer".into()).spawn(move || {
                while let Ok((client, id, level, muted)) = rx.recv() {
                    let state = mix(level, muted).ok();
                    client.send_message(Message::OutputVolumeState {
                        id, level: state.map(|s| s.0), muted: state.is_some_and(|s| s.1),
                    });
                }
            }).is_ok() {
                self.requests = Some(tx);
            }
        }
        if !self.requests.as_ref().is_some_and(|tx| tx.try_send((link.clone(), id, level, muted)).is_ok()) {
            link.send_message(Message::OutputVolumeState { id, level: None, muted: false });
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn monotonic_us() -> u64 {
    use rustix::time::{ClockId, clock_gettime};
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000
}

/// The way to one connected client. Cheap to clone; usable from any thread.
#[derive(Clone)]
pub struct Link {
    input: InputConfig,
    motion: Option<Arc<AtomicU64>>,
    cursor_epoch: Option<Arc<AtomicU32>>,
    // Keep samples, refusals and click replies in order, separate from media.
    #[cfg(unix)]
    pub(crate) feedback: Option<mpsc::Sender<crate::relay::FastToDaemon>>,
    frames: tokio::sync::mpsc::Sender<Out>,
    cursor: tokio::sync::mpsc::UnboundedSender<CursorMsg>,
    clock: Instant,
    frame_timing: bool,
    /// What is sent through this copy is the second display's picture.
    second: bool,
}

impl Link {
    /// The way to the same client for the picture of a second display in its session: frames
    /// sent through it are that display's, with their own count and their own fresh starts.
    /// Call [`Self::restart`] on it first, to say what the picture is. Its cursor is drawn
    /// into the picture (the cursor calls do nothing here).
    pub fn second(&self) -> Link {
        Link { second: true, ..self.clone() }
    }

    fn out(&self, out: Out) -> Out {
        if self.second { Out::Second(Box::new(out)) } else { out }
    }

    /// A link that leads to `LinkEnd` and not to a client: for a host program that reaches its
    /// client through another process (the Linux agent behind the system daemon). `elapsed_us`
    /// is what the client's session clock reads now, so both processes stamp alike.
    pub fn pipe(elapsed_us: u64) -> (Link, LinkEnd) {
        Self::agent_pipe(elapsed_us, None, InputConfig::default())
    }

    pub(crate) fn agent_pipe(elapsed_us: u64, origin: Option<u64>, input: InputConfig) -> (Link, LinkEnd) {
        let (frames, frame_rx) = tokio::sync::mpsc::channel::<Out>(4);
        let (cursor, cursor_rx) = tokio::sync::mpsc::unbounded_channel::<CursorMsg>();
        // Account for time spent handing off the desktop between processes.
        #[cfg(target_os = "linux")]
        let elapsed_us = origin.map_or(elapsed_us, |start| monotonic_us().saturating_sub(start));
        let now = Instant::now();
        let clock = now.checked_sub(Duration::from_micros(elapsed_us)).unwrap_or(now);
        let motion = (input.input_mode >= InputMode::Motion).then(|| Arc::new(AtomicU64::new(0)));
        let cursor_epoch = motion.as_ref().map(|_| Arc::new(AtomicU32::new(1)));
        let link = Link {
            frames, cursor, clock, frame_timing: origin.is_some(), second: false, input, motion, cursor_epoch,
            #[cfg(unix)]
            feedback: None,
        };
        (link, LinkEnd { frames: frame_rx, cursor: cursor_rx })
    }

    pub fn input_config(&self) -> InputConfig {
        self.input
    }

    #[cfg(unix)]
    pub(crate) fn motion_progress(&self) -> Option<Arc<AtomicU64>> {
        self.motion.clone()
    }

    pub fn measure_frames(&self) -> bool {
        self.frame_timing && !self.second
    }

    pub fn wants_pointer_curve(&self) -> bool {
        self.input.pointer_curve && !self.second
    }

    /// Start the picture afresh as something else: another size or codec, or another desktop
    /// altogether (the login screen giving way to the session). The client is told, drops what
    /// it has and waits for a keyframe, so the next frame sent must be one; frames count from
    /// 0 again. Returns false once the client is gone.
    pub fn restart(&self, accept: Accept) -> bool {
        // Stamp input on the handler thread before the next click can run.
        // Video may still be draining frames from the previous stream.
        if !self.second && let Some(epoch) = &self.cursor_epoch {
            epoch.fetch_add(1, Ordering::AcqRel);
        }
        self.frames.blocking_send(self.out(Out::Restart(accept))).is_ok()
    }

    /// This session's clock in microseconds: stamp each frame with it when it is captured.
    pub fn now_us(&self) -> u64 {
        self.clock.elapsed().as_micros() as u64
    }

    /// Send one encoded frame (HEVC Annex-B, or AV1 OBUs). Waits while the network is behind,
    /// so an encoder calling this is held back and frames get skipped before encoding, never
    /// after. Returns false once the client is gone.
    pub fn send_frame(&self, data: &[u8], key: bool, capture_us: u64) -> bool {
        self.send_frame_with_timing(data, key, false, capture_us, None)
    }

    /// As [`Self::send_frame`], for the first frame after a reported loss that leans on nothing
    /// the client missed: the client picks the picture up again at it.
    pub fn send_recovery_frame(&self, data: &[u8], capture_us: u64) -> bool {
        self.send_frame_with_timing(data, false, true, capture_us, None)
    }

    /// As [`Self::send_frame`] or [`Self::send_recovery_frame`], with optional readings of
    /// [`Self::now_us`] immediately before and after the encoder call.
    pub fn send_frame_with_timing(&self, data: &[u8], key: bool, recovery: bool, capture_us: u64, encode_us: Option<Range<u64>>) -> bool {
        let frame = Frame { data: data.to_vec(), key, recovery, capture_us, encode_us };
        self.frames.blocking_send(self.out(Out::Frame(frame))).is_ok()
    }

    /// The cursor's image changed (for clients that draw it themselves). Zero size: no cursor.
    pub fn cursor_shape(&self, shape: CursorShape) {
        if self.second {
            return;
        }
        let _ = self.cursor.send(CursorMsg::Shape(shape));
    }

    /// Where the cursor is, as fractions of the display; `visible` false when it isn't on it.
    pub fn cursor_at(&self, x: f32, y: f32, visible: bool) {
        self.cursor_at_motion(x, y, visible, None);
    }

    /// Sample before and after the OS cursor query. An input callback in
    /// progress has no stable motion number to attach to that position.
    pub fn cursor_motion(&self) -> Option<u64> {
        let id = self.motion.as_ref()?.load(Ordering::SeqCst);
        (id != u64::MAX).then_some(id)
    }

    /// The primary picture's epoch at the time of a cursor sample.
    pub fn cursor_epoch(&self) -> Option<u16> {
        self.cursor_epoch.as_ref().map(|epoch| epoch.load(Ordering::Acquire) as u16)
    }

    pub fn cursor_at_motion(&self, x: f32, y: f32, visible: bool, motion: Option<u64>) {
        // A poll overlapping injection cannot anchor a visible pointer. The
        // post-publication wake requests a fresh sample. Always pass hides.
        if self.second || (visible && self.motion.is_some() && motion.is_none()) {
            return;
        }
        let sampled_epoch = self.cursor_epoch();
        #[cfg(unix)]
        if let Some(tx) = &self.feedback {
            let _ = tx.send(crate::relay::FastToDaemon::CursorAt { x, y, visible, motion, epoch: sampled_epoch });
            return;
        }
        self.relay_cursor_at(x, y, visible, motion, sampled_epoch);
    }

    /// The desktop already checked the sample against its injection progress.
    /// Its epoch must survive any restart queued while the sample was in transit.
    pub fn relay_cursor_at(&self, x: f32, y: f32, visible: bool, motion: Option<u64>, sampled_epoch: Option<u16>) {
        if self.second { return; }
        let _ = self.cursor.send(CursorMsg::At { x, y, visible, motion, sampled_epoch });
    }

    /// Call inside the input callback, before the next motion ID is visible.
    pub fn motion_refused(&self) {
        if self.motion.as_ref().is_some_and(|id| id.load(Ordering::SeqCst) == u64::MAX) {
            #[cfg(unix)]
            if let Some(tx) = &self.feedback {
                let _ = tx.send(crate::relay::FastToDaemon::MotionRefused);
                return;
            }
            self.relay_motion_refused();
        }
    }

    /// A refusal validated inside the agent's callback can arrive after the
    /// broker has finished writing the motion and published its own progress.
    pub fn relay_motion_refused(&self) {
        let _ = self.cursor.send(CursorMsg::MotionRefused);
    }

    /// Send one of the feature messages (`sound_format`, `camera_keyframe`, `status`,
    /// `file_result`): see docs/PROTOCOL.md, "Features". Never blocks.
    pub fn send_message(&self, message: Message) {
        let _ = self.cursor.send(CursorMsg::Message(message));
    }

    /// Send one packet of the desktop's sound (after the client's `Message::Sound { on: true }`
    /// and this host's `Message::SoundFormat`). `seq` counts up by one per packet; `start`
    /// marks the first after a pause. Never blocks: a packet the network can't take is dropped.
    pub fn send_sound(&self, start: bool, seq: u32, time_us: u64, data: &[u8]) {
        let _ = self.cursor.send(CursorMsg::Sound(Packet { kind: media::KIND_SOUND, start, seq, time_us, data: data.to_vec() }));
    }

    /// Send virtual game controller vibration (large low-frequency / small high-frequency motor,
    /// 0–255) back to the client on `pad` (0–3). Never blocks.
    pub fn rumble(&self, pad: u8, large: u8, small: u8) {
        if self.second {
            return;
        }
        let _ = self.cursor.send(CursorMsg::Rumble(pad, large, small));
    }

    /// Start sending a blob (`media::BLOB_CLIPBOARD` or `media::BLOB_FILE`) with this JSON
    /// header; write its content to what comes back.
    pub fn open_blob(&self, kind: u8, header: String) -> BlobSender {
        let (sender, content) = BlobSender::pair();
        let _ = self.cursor.send(CursorMsg::Blob { kind, header, content });
        sender
    }
}

pub(crate) enum Call {
    Connected(ClientInfo, Link, tokio::sync::oneshot::Sender<Result<Accept, String>>, mpsc::Receiver<Work>),
    Keyframe,
    Lost(u32, u32),
    Input(Input),
    ReleaseInput(String),
    EndJoinedInput(Arc<Gate>),
    Message(Message, Option<Fence>),
    Mic(Packet),
    Camera(remoteman_proto::video::Frame),
    /// With what holds the sender back until the handler has dealt with it.
    Blob(BlobEvent, Option<tokio::sync::OwnedSemaphorePermit>),
    Left,
    Notice(ConnectionEvent),
    MayJoin(String, String, tokio::sync::oneshot::Sender<bool>),
}

/// The permissions and the log, shared by the host's tasks. A [`Gate`] asks them about one
/// device.
pub(crate) struct State {
    input: Mutex<Option<input::Route>>,
    input_clock: Option<fn() -> i64>,
    supervised_input: bool,
    perms: PermissionStore,
    log: ConnectionLog,
    /// Called, on the handler's thread, with each notice (see [`Host::set_notice_hook`]).
    notice: Mutex<Option<Box<dyn FnMut(&ConnectionEvent) + Send>>>,
    /// The second factor (docs/PROTOCOL.md, "Second factor"): the secret, the devices that need
    /// not be asked, the count of wrong codes.
    factor: SecondFactorStore,
    /// How long a device has to answer the host's ask for a code (60 s; [`Host::set_second_factor_wait`]).
    factor_wait: std::sync::atomic::AtomicU64,
    /// This computer's name, for the authenticator app's list.
    name: String,
    /// What a device that connects while another is using the computer does
    /// ([`SecondDevice`], as 0, 1, 2), kept in `host/second_device`.
    second: std::sync::atomic::AtomicU8,
    second_path: PathBuf,
}

impl State {
    fn second_device(&self) -> SecondDevice {
        SecondDevice::from_u8(self.second.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or_default()
    }
}

/// What the device being served may do, asked again at each use so a change applies at once.
pub(crate) struct Gate {
    conn: Connection,
    lead: Option<Arc<Gate>>,
    ended: AtomicBool,
    // A supervised grant can only be obtained at connection time. Readers,
    // queued work and the backend all observe the same one-way withdrawal.
    input_revoked: AtomicBool,
    pub(crate) state: Arc<State>,
    pub(crate) fingerprint: String,
}

impl Gate {
    fn new(state: &Arc<State>, conn: &Connection, fingerprint: String, lead: Option<Arc<Gate>>) -> Arc<Self> {
        let denied = state.supervised_input && (lead.is_some() || !state.perms.get(&fingerprint).input);
        Arc::new(Self {
            state: state.clone(), conn: conn.clone(), fingerprint, lead,
            ended: AtomicBool::new(false), input_revoked: AtomicBool::new(denied),
        })
    }

    pub(crate) fn get(&self) -> Permissions {
        let mut permissions = self.state.perms.get(&self.fingerprint);
        if self.state.supervised_input {
            permissions.input &= !self.input_revoked.load(Ordering::Acquire);
        }
        permissions
    }
}

/// Whether a message from the client is one its permissions let through. Asking for a thing
/// to start is what is refused; saying it stopped always goes through.
fn message_allowed(m: &Message, p: &Permissions) -> bool {
    match m {
        Message::OutputVolume { .. } => p.input && p.sound,
        Message::Sound { on, .. } => !on || p.sound,
        Message::Mic { on, .. } => !on || p.mic,
        Message::Camera { on, .. } => !on || p.camera,
        Message::Clipboard { on } => !on || p.clipboard,
        Message::FileResult { .. } => p.files,
        _ => true,
    }
}

/// What a host program that isn't a [`HostHandler`] with its own `bitrate` gives the core to
/// follow the network with instead (see [`Host::set_bitrate_hook`]): its default rate, and what
/// to call with each new target.
struct BitrateHook {
    default: u32,
    apply: Box<dyn FnMut(u32) + Send>,
}

/// Every host the core runs lists `parity` (docs/PROTOCOL.md, "Parity"), and every host that
/// accepts `input` also lists `input_datagram` (unreliable QUIC datagrams for cumulative relative
/// pointer moves and analog gamepad updates): the core handles both transparently.
fn with_parity(mut features: Vec<String>) -> Vec<String> {
    if !features.iter().any(|f| f == "parity") {
        features.push("parity".into());
    }
    if features.iter().any(|f| f == "input") && !features.iter().any(|f| f == "input_datagram") {
        features.push("input_datagram".into());
    }
    // These are per-session capabilities, never static host features.
    features.retain(|f| !matches!(f.as_str(), input_preview::FEATURE | input_preview::CURSOR_MOTION | input_preview::CURSOR_ABSOLUTE | input_preview::CURSOR_CLICK | input_preview::POINTER_CURVE));
    features
}

// Only hosts implementing the combined injection may offer it. Each connection
// must also negotiate numbered absolute motion before using this record.
fn negotiate_button_at(features: &mut Vec<String>, options: &HostOptions, absolute: bool) -> bool {
    let enabled = absolute
        && options.features.iter().any(|f| f == input_preview::BUTTON_AT)
        && features.iter().any(|f| f == input_preview::BUTTON_AT);
    if !enabled {
        features.retain(|f| f != input_preview::BUTTON_AT);
    }
    enabled
}

/// The bitrate following the network, for the connected client, on the handler's thread.
#[derive(Default)]
struct Follow {
    /// Whether anything takes the new targets.
    follows: bool,
    /// What the host encodes at when the client set no ceiling.
    default: u32,
    /// The ceiling the client set (0: none).
    asked: u32,
    control: Option<RateController>,
}

impl Follow {
    fn start(handler: &mut dyn HostHandler, hook: &Mutex<Option<BitrateHook>>) -> Self {
        let own = handler.default_bitrate();
        let hooked = hook.lock().unwrap().as_ref().map(|h| h.default);
        let default = if own > 0 { own } else { hooked.unwrap_or(0) };
        let mut f = Self { follows: own > 0 || hooked.is_some(), default, asked: 0, control: None };
        f.rebuild();
        f
    }

    fn rebuild(&mut self) {
        let ceiling = if self.asked > 0 { self.asked } else { self.default };
        self.control = (self.follows && ceiling > 0).then(|| RateController::new(ceiling));
    }

    /// The client's `configure`: the host applied its ceiling itself, and the picture may have
    /// started afresh at it, so the target starts again from there.
    fn configured(&mut self, bitrate: Option<u32>) {
        if let Some(b) = bitrate {
            self.asked = b;
        }
        self.rebuild();
    }

    /// Put a new target into effect: the host's encoder, and the client's `status`.
    fn apply(&self, step: Option<u32>, handler: &mut dyn HostHandler, hook: &Mutex<Option<BitrateHook>>, link: &Mutex<Option<Link>>) {
        let Some(target) = step else { return };
        match hook.lock().unwrap().as_mut() {
            Some(h) if handler.default_bitrate() == 0 => (h.apply)(target),
            _ => handler.bitrate(target),
        }
        if let Some(link) = link.lock().unwrap().as_ref() {
            link.send_message(Message::Status { bitrate: Some(target), host_us: None });
        }
    }
}

/// A device this host trusts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Device {
    /// The fingerprint of its certificate: what it is trusted by.
    pub fingerprint: String,
    /// The name it gave in its last hello, or the address it paired from until it has said one.
    pub name: String,
    /// It is a client connected right now (the one being served, or one that joined it).
    pub connected: bool,
    /// It is connected as a second device that joined the session of another.
    pub joined: bool,
}

/// The current lead, including the interval before the input worker starts.
type Who = Arc<Mutex<Option<Arc<Gate>>>>;

/// A device that connected while pairing was open and waits for the host's owner.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PendingDevice {
    pub name: String,
    pub fingerprint: String,
    /// What the device shows too, if it is the device its owner thinks it is.
    pub code: String,
    /// How long the owner has left to answer.
    pub seconds: u32,
}

/// How long the owner has to confirm a new device.
const CONFIRM_SECONDS: u32 = 60;

/// Pairing that waits for its owner's word.
#[derive(Default)]
struct Confirm {
    /// This host's own fingerprint: half of what the code is made from.
    own: String,
    /// A new device is held until the owner says yes ([`Host::decide`]); otherwise it is
    /// trusted as soon as it connects while pairing is open.
    wanted: std::sync::atomic::AtomicBool,
    waiting: Mutex<Option<(PendingDevice, Instant, tokio::sync::oneshot::Sender<bool>)>>,
    /// When [`Host::pending`] was last asked: the sign that somebody (the owner's app) is there to
    /// answer. With `approver_wait` (ms, 0: off) a device that waits that long with nobody having
    /// asked is turned away at once instead of after the full minute.
    last_look: Mutex<Option<Instant>>,
    approver_wait: std::sync::atomic::AtomicU64,
}

pub struct Host {
    /// The session joiners join, while one is up.
    lead: LeadSlot,
    confirm: Arc<Confirm>,
    runtime: Option<tokio::runtime::Runtime>,
    endpoint: remoteman_transport::Endpoint,
    trust: Arc<Trust>,
    link: Arc<Mutex<Option<Link>>>,
    hook: Arc<Mutex<Option<BitrateHook>>>,
    who: Who,
    /// What this host can do, as the next hello will say it.
    features: Arc<Mutex<Vec<String>>>,
    pub(crate) state: Arc<State>,
    calls: Mutex<mpsc::Sender<Call>>,
    /// Told once the handler thread has ended and let go of everything it held.
    handler_done: Mutex<mpsc::Receiver<()>>,
    /// This host's certificate fingerprint, for pairing by hand.
    pub fingerprint: String,
    /// The address actually listened on.
    pub address: SocketAddr,
}

/// The fingerprint of the host whose state is in `state` (its identity is in `state/host`, as
/// [`Host::start`] keeps it), the identity made first if there is none: what a viewer checks
/// this host against, without starting it.
pub fn fingerprint(state: &std::path::Path) -> Result<String> {
    Ok(Identity::load_or_create(&state.join("host"))?.fingerprint)
}

impl Host {
    /// Start listening. `handler` is called on a thread of its own from here on.
    pub fn start(options: HostOptions, handler: impl HostHandler) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("remoteman").enable_all().build()?;
        let identity = Identity::load_or_create(&options.state.join("host"))?;
        let trust = Arc::new(Trust::load(&options.state.join("host/trusted")));
        trust.set_pairing(options.pair);
        let endpoint = {
            let _in_runtime = runtime.enter();
            listen_with_relay(options.listen, &identity, trust.clone(), options.wan_relay.clone())?
        };
        let address = endpoint.local_addr()?;

        // The handler lives on its own thread, so its calls come one at a time and may block.
        let (calls, call_rx) = mpsc::channel::<Call>();
        let mut handler: Box<dyn HostHandler> = Box::new(handler);
        let (done, handler_done) = mpsc::channel::<()>();
        let link: Arc<Mutex<Option<Link>>> = Arc::default();
        let hook: Arc<Mutex<Option<BitrateHook>>> = Arc::default();
        let state = Arc::new(State { input: Mutex::default(), input_clock: handler.input_clock(), supervised_input: handler.supervised_input(), perms: PermissionStore::load(&options.state.join("host/permissions.json")), log: ConnectionLog::open(&options.state.join("connections.log")), notice: Mutex::default(), factor: SecondFactorStore::load(&options.state.join("host/second_factor.json")), factor_wait: 60_000.into(), name: options.name.clone(), second: (std::fs::read_to_string(options.state.join("host/second_device")).ok().and_then(|s| SecondDevice::parse(&s)).unwrap_or_default() as u8).into(), second_path: options.state.join("host/second_device") });
        let (thread_link, thread_hook, thread_state) = (link.clone(), hook.clone(), state.clone());
        std::thread::Builder::new().name("remoteman host".into()).spawn(move || {
            let (link, hook, state) = (thread_link, thread_hook, thread_state);
            let clock = Instant::now();
            let mut follow = Follow::default();
            let mut worker = None;
            let mut held = input::Held::default();
            // Drop pending configuration fences before joining on unwind.
            let inbox = call_rx;
            loop {
                let mut call = match inbox.recv_timeout(Duration::from_millis(250)) {
                    Ok(call) => Some(call),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                if let Some(Call::Input(input)) = &mut call {
                    input.dequeued();
                }
                let now = clock.elapsed().as_millis() as u64;
                // The bitrate following the network: a step up after a clean stretch.
                let mut step = follow.control.as_mut().and_then(|c| c.tick(now));
                let Some(call) = call else {
                    follow.apply(step, &mut *handler, &hook, &link);
                    continue;
                };
                match call {
                    Call::Connected(client, link_to_client, reply, rx) => {
                        drop(worker.take());
                        held = input::Held::default();
                        let answer = handler.connected(&client, link_to_client).and_then(|accept| {
                            match Worker::start(&state, handler.input_backend(), rx) {
                                Ok(started) => {
                                    worker = started;
                                    Ok(accept)
                                }
                                Err(e) => {
                                    handler.left();
                                    Err(format!("cannot start input worker: {e}"))
                                }
                            }
                        });
                        follow = if answer.is_ok() { Follow::start(&mut *handler, &hook) } else { Follow::default() };
                        step = None;
                        let _ = reply.send(answer);
                    }
                    Call::Keyframe => handler.keyframe(),
                    Call::Lost(first, last) => {
                        handler.lost(first, last);
                        step = follow.control.as_mut().and_then(|c| c.loss(now)).or(step);
                    }
                    Call::Input(input) => input.deliver(&mut *handler, &mut held),
                    Call::ReleaseInput(owner) => held.release(&owner, &mut *handler),
                    Call::EndJoinedInput(owner) => held.end_device(&owner, &mut *handler),
                    Call::Message(message, fence) => {
                        let _resume = fence.map(Fence::wait);
                        handler.message(&message);
                        if let Message::Configure { bitrate, .. } = &message {
                            follow.configured(*bitrate);
                        }
                    }
                    Call::Mic(packet) => handler.mic(&packet),
                    Call::Camera(frame) => handler.camera(&frame),
                    Call::Blob(event, held) => {
                        handler.blob(&event);
                        drop(held);
                    }
                    Call::Notice(event) => {
                        handler.notice(&event);
                        if let Some(f) = state.notice.lock().unwrap().as_mut() {
                            f(&event);
                        }
                    }
                    Call::Left => {
                        drop(worker.take());
                        if state.supervised_input {
                            held.release_all(&mut *handler);
                        }
                        held = input::Held::default();
                        handler.left();
                        follow = Follow::default();
                        step = None;
                    }
                    Call::MayJoin(lead_fp, join_fp, reply) => {
                        let _ = reply.send(handler.may_join(&lead_fp, &join_fp));
                    }
                }
                follow.apply(step, &mut *handler, &hook, &link);
            }
            // Nothing more will come: whatever the handler still holds is let go of here,
            // and whoever is stopping the host is told when that is done.
            drop(worker);
            if state.supervised_input {
                held.release_all(&mut *handler);
            }
            drop(handler);
            let _ = done.send(());
        })?;

        let who = Who::default();
        let features = Arc::new(Mutex::new(with_parity(options.features.clone())));
        let confirm = Arc::new(Confirm { own: identity.fingerprint.clone(), ..Confirm::default() });
        let lead = LeadSlot::default();
        runtime.spawn(accept_loop(endpoint.clone(), trust.clone(), options, calls.clone(), link.clone(), who.clone(), features.clone(), confirm.clone(), state.clone(), lead.clone()));
        Ok(Self { lead, confirm, runtime: Some(runtime), endpoint, trust, link, hook, who, features, state, calls: Mutex::new(calls), handler_done: Mutex::new(handler_done), fingerprint: identity.fingerprint, address })
    }

    /// Let the next unknown device in (it is remembered and pairing turns itself off), or stop
    /// doing so.
    pub fn set_pairing(&self, on: bool) {
        self.trust.set_pairing(on);
    }

    pub fn pairing(&self) -> bool {
        self.trust.pairing()
    }

    /// Whether a new device waits for [`Host::decide`] before it is trusted (off to begin
    /// with: it is trusted as soon as it connects while pairing is open).
    pub fn set_confirm(&self, on: bool) {
        self.confirm.wanted.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// For a host that runs where nobody may be there to answer (a Windows service at the sign-in
    /// screen): a new device that has waited this long without anybody having called [`Host::pending`]
    /// since it came is refused, with "Nobody is signed in on this PC to accept the device", rather
    /// than left waiting out the minute. The owner's app asks about once a second, so it is "there".
    pub fn set_approver_wait(&self, wait: Option<Duration>) {
        self.confirm.approver_wait.store(wait.map_or(0, |w| w.as_millis() as u64), std::sync::atomic::Ordering::Relaxed);
    }

    /// The device waiting to be confirmed, if there is one.
    pub fn pending(&self) -> Option<PendingDevice> {
        *self.confirm.last_look.lock().unwrap() = Some(Instant::now());
        let waiting = self.confirm.waiting.lock().unwrap();
        let (device, since, _) = waiting.as_ref()?;
        Some(PendingDevice { seconds: CONFIRM_SECONDS.saturating_sub(since.elapsed().as_secs() as u32), ..device.clone() })
    }

    /// Trust the waiting device from now on, or turn it away. `false`: none was waiting.
    pub fn decide(&self, accept: bool) -> bool {
        match self.confirm.waiting.lock().unwrap().take() {
            Some((_, _, answer)) => answer.send(accept).is_ok(),
            None => false,
        }
    }

    /// Change what this host can do while it runs (its owner switched a feature on or off).
    /// The next client's hello says so, and the connected one is told with a `features`
    /// message; nothing is restarted. Messages for a feature that is off are the handler's
    /// to ignore.
    pub fn set_features(&self, features: Vec<String>) {
        let features = with_parity(features);
        *self.features.lock().unwrap() = features;
        self.send_features();
    }

    /// Tell the connected client (and any joined devices) what they may use now: the host's
    /// features less what their permissions take away.
    fn send_features(&self) {
        let host_features = self.features.lock().unwrap().clone();
        let lead = self.who.lock().unwrap().clone();
        if let (Some(link), Some(lead)) = (self.link(), lead) {
            let mut features = lead.get().filter(&host_features);
            link.input.input_mode.advertise(&mut features);
            // Negotiated input extensions are established only in HostHello.
            features.retain(|f| f != input_preview::BUTTON_AT);
            link.send_message(Message::Features { features });
        }
        if let Some(lead) = self.lead.lock().unwrap().as_ref() {
            lead.update_features(&host_features, &self.state.perms, None);
        }
    }

    /// What a device may do (everything, for one nobody has restricted).
    pub fn permissions(&self, fingerprint: &str) -> Permissions {
        self.state.perms.get(fingerprint)
    }

    /// Change what a device may do. Kept across restarts. If it is the connected one it is
    /// told at once with a `features` message, and the handler is told to switch off what was
    /// taken away (sound, microphone, camera and clipboard sharing, as if the client had
    /// stopped them); input, files and the rest are dropped by the core from this moment.
    pub fn set_permissions(&self, fingerprint: &str, permissions: Permissions) -> Result<()> {
        // Serialize with lead registration and with a concurrent re-grant.
        // Publish withdrawal before persistence or waiting for the worker FIFO.
        let (before, connected, saved) = {
            let who = self.who.lock().unwrap();
            let lead = who.as_ref().filter(|gate| gate.fingerprint == fingerprint);
            let before = self.state.perms.get(fingerprint);
            if self.state.supervised_input && !permissions.input && let Some(gate) = lead {
                gate.input_revoked.store(true, Ordering::Release);
            }
            // set changes the in-memory map even if writing the file fails.
            let saved = self.state.perms.set(fingerprint, permissions);
            if before != permissions {
                let revoke = (before.input && !permissions.input).then_some(fingerprint);
                self.state.input_barrier(&self.calls.lock().unwrap(), revoke);
            }
            (before, lead.is_some(), saved)
        };
        if connected {
            self.send_features();
            if before.sound && !permissions.sound {
                self.tell_handler(Message::Sound { on: false, channels: 0 });
            }
            if before.mic && !permissions.mic {
                self.tell_handler(Message::Mic { on: false, codec: String::new(), rate: 0, channels: 0, frame_us: 0 });
            }
            if before.camera && !permissions.camera {
                self.tell_handler(Message::Camera { on: false, codec: String::new(), width: 0, height: 0, fps: 0 });
            }
            if before.clipboard && !permissions.clipboard {
                self.tell_handler(Message::Clipboard { on: false });
            }
        } else if let Some(lead) = self.lead.lock().unwrap().as_ref() {
            let host_features = self.features.lock().unwrap().clone();
            lead.update_features(&host_features, &self.state.perms, Some(fingerprint));
        }
        saved
    }

    /// Whether devices must give a code from an authenticator app (`Some`, with how many are
    /// remembered so as not to be asked), or not (`None`).
    pub fn second_factor(&self) -> Option<SecondFactorStatus> {
        self.state.factor.enabled().then(|| SecondFactorStatus { remembered: self.state.factor.remembered(second_factor::now()) })
    }

    /// Start turning the second factor on: a new secret, which the owner puts into an authenticator
    /// app. It is asked for only after [`Host::confirm_second_factor`] has had a right code. Fails
    /// if it is on already.
    pub fn enable_second_factor(&self) -> Result<SecondFactorSetup> {
        let secret = self.state.factor.enable()?;
        Ok(SecondFactorSetup { uri: second_factor::otpauth_uri(&self.state.name, &secret), grouped: second_factor::grouped(&secret), secret })
    }

    /// The code the app shows for the secret of [`Host::enable_second_factor`]: if it is right the
    /// second factor is on from now.
    pub fn confirm_second_factor(&self, code: &str) -> bool {
        self.state.factor.confirm(code, second_factor::now()).unwrap_or(false)
    }

    /// Turn the second factor off and throw the secret and the remembered devices away.
    pub fn disable_second_factor(&self) -> Result<()> {
        self.state.factor.disable()
    }

    /// Ask every device for a code again, even those told "don't ask again".
    pub fn forget_remembered(&self) -> Result<()> {
        self.state.factor.forget_remembered()
    }

    /// For tests: how long a device has to answer the ask for a code.
    pub fn set_second_factor_wait(&self, wait: Duration) {
        self.state.factor_wait.store(wait.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    /// For a host program whose handler doesn't implement [`HostHandler::notice`] (the C
    /// interface): `notice` is called, on the handler's thread, with each event the handler's
    /// own `notice` would get.
    pub fn set_notice_hook(&self, notice: impl FnMut(&ConnectionEvent) + Send + 'static) {
        *self.state.notice.lock().unwrap() = Some(Box::new(notice));
    }

    /// Take the hook of [`Self::set_notice_hook`] away.
    pub fn clear_notice_hook(&self) {
        *self.state.notice.lock().unwrap() = None;
    }

    /// The last `n` lines of the connection log, oldest first.
    pub fn connections(&self, n: usize) -> Vec<ConnectionEvent> {
        self.state.log.last(n)
    }

    /// Make the core lower and raise the picture's bitrate with the network for a host program
    /// whose handler doesn't implement [`HostHandler::bitrate`] (the C interface): `apply` is
    /// called, on the handler's thread, with each new target in bits a second, never above the
    /// client's ceiling or `default` (what the host encodes at when the client set none; 0:
    /// nothing is followed until the client sets one). Takes effect for the next client.
    pub fn set_bitrate_hook(&self, default: u32, apply: impl FnMut(u32) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(BitrateHook { default, apply: Box::new(apply) });
    }

    /// Hand the handler a message as if the client had sent it, on the handler's own thread
    /// and in turn with everything else: how the host program itself switches something off
    /// for the connected client (`Message::Clipboard { on: false }` when its owner stops
    /// allowing the clipboard, say).
    pub fn tell_handler(&self, message: Message) {
        self.state.message(&self.calls.lock().unwrap(), message);
    }

    /// What a device that connects while another is using this computer does. Takes effect for
    /// the next connection; kept with the host's state.
    pub fn set_second_device(&self, mode: SecondDevice) {
        self.state.second.store(mode as u8, std::sync::atomic::Ordering::Relaxed);
        let _ = std::fs::write(&self.state.second_path, mode.as_str());
    }

    pub fn second_device(&self) -> SecondDevice {
        self.state.second_device()
    }

    /// Every device this host trusts, in the order they were paired.
    pub fn devices(&self) -> Vec<Device> {
        let connected = self.who.lock().unwrap().as_ref().map(|gate| gate.fingerprint.clone());
        let joined = self.lead.lock().unwrap().as_ref().map(|l| l.joined()).unwrap_or_default();
        self.trust.list().into_iter().map(|(fingerprint, name)| Device { connected: connected.as_deref() == Some(&fingerprint) || joined.contains(&fingerprint), joined: joined.contains(&fingerprint), fingerprint, name }).collect()
    }

    /// Stop trusting a device. It is dropped if it is the one connected, and refused from now
    /// on until it is paired again. Says whether it was trusted.
    pub fn revoke(&self, fingerprint: &str) -> Result<bool> {
        let was = self.trust.remove(fingerprint)?;
        let _ = self.state.perms.forget(fingerprint);
        let _ = self.state.factor.forget_device(fingerprint);
        if let Some(lead) = self.lead.lock().unwrap().as_ref() {
            lead.close_device(fingerprint, CLOSE_REVOKED, b"this device is no longer trusted here");
        }
        let who = self.who.lock().unwrap();
        if let Some(gate) = who.as_ref() {
            if gate.fingerprint == fingerprint {
                gate.conn.close(CLOSE_REVOKED.into(), b"this device is no longer trusted here");
            }
        }
        Ok(was)
    }

    /// Drop the connected client and keep listening. It stays trusted, so it may come back.
    /// Says whether there was one.
    pub fn drop_client(&self) -> bool {
        match self.who.lock().unwrap().as_ref() {
            Some(gate) => {
                gate.conn.close(CLOSE_DROPPED.into(), b"the host ended the connection");
                true
            }
            None => false,
        }
    }

    /// Drop the connected client with these words as the closing reason (one that begins
    /// `locked: ` asks the client for its user's password, as an `error` with that code does;
    /// docs/PROTOCOL.md, "A locked host"). It stays trusted. Says whether there was one.
    pub fn close_client(&self, reason: &str) -> bool {
        match self.who.lock().unwrap().as_ref() {
            Some(gate) => {
                gate.conn.close(CLOSE_DROPPED.into(), reason.as_bytes());
                true
            }
            None => false,
        }
    }

    /// The connected client, if there is one.
    pub fn link(&self) -> Option<Link> {
        self.link.lock().unwrap().clone()
    }

    /// Stop listening and drop the client.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.endpoint.close(0u32.into(), b"bye");
        if let Some(rt) = self.runtime.take() {
            let endpoint = self.endpoint.clone();
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_millis(500), endpoint.wait_idle()).await });
            rt.shutdown_timeout(Duration::from_secs(1));
            // The handler is still taking down what the client had (its display, the encoder
            // and its GPU context). A program that exits in the middle of that can hang in
            // the GPU driver's own exit code, so wait for it: the handler's thread ends once
            // nothing can call it any more.
            let (closed, _) = mpsc::channel::<Call>();
            *self.calls.lock().unwrap() = closed;
            let _ = self.handler_done.lock().unwrap().recv_timeout(Duration::from_secs(5));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Why the host closed a connection, as the code of the close: 0 it stopped or another device
/// took over, 1 something failed, 2 the host's owner ended it, 3 the device's trust was taken away.
pub const CLOSE_DROPPED: u32 = 2;
pub const CLOSE_REVOKED: u32 = 3;

/// A client that has passed pairing confirmation, protocol version check, and second-factor
/// verification and is ready to take over or start its session.
struct Admitted {
    conn: Connection,
    fingerprint: String,
    send: remoteman_transport::SendStream,
    recv: RecvStream,
    name: String,
    display: remoteman_proto::control::Display,
    decoders: Vec<remoteman_proto::control::Mode>,
    cursor: bool,
    unlock: Option<String>,
    way_in: Option<String>,
    parity: bool,
    frame_timing: bool,
    input_mode: InputMode,
    absolute_motion: bool,
    button_at: bool,
    pointer_curve: bool,
    click_feedback: bool,
}

#[allow(clippy::too_many_arguments)]
async fn admit(
    conn: &Connection,
    fingerprint: &str,
    options: &HostOptions,
    calls: &mpsc::Sender<Call>,
    trust: &Trust,
    state: &Arc<State>,
    offered: Vec<String>,
    held: Option<Arc<Confirm>>,
    fresh: bool,
    join_control: Option<bool>,
) -> Result<Admitted> {
    let address = conn.remote_address().to_string();
    let record = |event: ConnectionEvent| {
        state.log.append(&event);
        if event.event != "left" {
            let _ = calls.send(Call::Notice(event));
        }
    };
    let (mut send, mut recv, hello) = greet(conn).await?;
    let Message::ClientHello { proto, name, display, decoders, cursor, unlock, way_in, parity, frame_timing, input_preview, cursor_motion, cursor_absolute, cursor_click, pointer_curve } = hello else {
        bail!("the first message wasn't client_hello");
    };
    if let Some(confirm) = held {
        confirm_held(conn, &confirm, fingerprint, name.trim(), &mut send, trust, &record).await?;
    }
    if fresh {
        record(ConnectionEvent::new("paired", name.trim(), fingerprint, &address));
    }
    let factor = state.factor.required_for(fingerprint, second_factor::now());
    if factor && state.factor.is_refused(fingerprint, second_factor::now()) {
        let message = "Too many wrong codes. Try again in 10 minutes.";
        let mut event = ConnectionEvent::new("refused", name.trim(), fingerprint, &address);
        event.reason = message.into();
        record(event);
        let _ = write_message(&mut send, &Message::Error { code: "second_factor".into(), message: message.into() }).await;
        let _ = send.finish();
        tokio::time::sleep(Duration::from_millis(200)).await;
        bail!("the device is refused for wrong second-factor codes");
    }
    let mut features = state.perms.get(fingerprint).filter(&offered);
    if let Some(control) = join_control {
        features = join::features(features, control);
    }
    let parity = parity && features.iter().any(|f| f == "parity");
    let mut input_mode = if join_control.is_some() {
        InputMode::Legacy
    } else {
        options.input_mode.negotiate(&features, input_preview, cursor && cursor_motion, cursor && cursor_click)
    };
    if state.supervised_input && input_mode == InputMode::Clicks {
        input_mode = InputMode::Motion;
    }
    let absolute_motion = join_control.is_none() && input_mode >= InputMode::Motion && cursor_absolute;
    let button_at = join_control.is_none() && negotiate_button_at(&mut features, options, absolute_motion);
    let send_pointer_curve = join_control.is_none() && input_mode >= InputMode::Motion && pointer_curve;
    let click_feedback = join_control.is_none() && input_mode == InputMode::Clicks && !state.supervised_input;
    input_mode.advertise(&mut features);
    if absolute_motion {
        features.push(input_preview::CURSOR_ABSOLUTE.into());
    }
    if send_pointer_curve {
        features.push(input_preview::POINTER_CURVE.into());
    }
    write_message(&mut send, &Message::HostHello { proto: remoteman_proto::PROTO, name: options.name.clone(), os: options.os.clone(), features, second_factor: factor.then(|| "totp".to_owned()) }).await?;
    if !name.trim().is_empty() {
        let _ = trust.rename(fingerprint, name.trim());
    }
    if proto != remoteman_proto::PROTO {
        let message = format!("this host speaks protocol {}", remoteman_proto::PROTO);
        let _ = write_message(&mut send, &Message::Error { code: "unsupported".into(), message }).await;
        bail!("the client speaks protocol {proto}");
    }
    if factor {
        ask_second_factor(&mut send, &mut recv, state, fingerprint, name.trim(), &address, &record).await?;
    }
    Ok(Admitted { conn: conn.clone(), fingerprint: fingerprint.to_owned(), send, recv, name, display, decoders, cursor, unlock, way_in, parity, frame_timing, input_mode, absolute_motion, button_at, pointer_curve: send_pointer_curve, click_feedback })
}

async fn accept_loop(endpoint: remoteman_transport::Endpoint, trust: Arc<Trust>, options: HostOptions, calls: mpsc::Sender<Call>, current_link: Arc<Mutex<Option<Link>>>, who: Who, features: Arc<Mutex<Vec<String>>>, confirm: Arc<Confirm>, state: Arc<State>, lead_slot: LeadSlot) {
    let options = Arc::new(options);
    let mut current: Option<(tokio::task::JoinHandle<()>, Connection)> = None;
    // Bound concurrent unauthenticated handshakes so slow/stalled peers cannot DoS accept_loop.
    let handshake_slots = Arc::new(tokio::sync::Semaphore::new(32));
    // Devices that have finished handshake + pairing confirmation + 2FA and are ready to take over.
    let (admitted_tx, mut admitted_rx) = tokio::sync::mpsc::unbounded_channel::<Admitted>();
    loop {
        tokio::select! {
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                let Ok(permit) = handshake_slots.clone().try_acquire_owned() else {
                    drop(incoming);
                    continue;
                };
                let (trust, options, calls, features, confirm, state, lead_slot, admitted_tx) = (
                    trust.clone(),
                    options.clone(),
                    calls.clone(),
                    features.clone(),
                    confirm.clone(),
                    state.clone(),
                    lead_slot.clone(),
                    admitted_tx.clone(),
                );
                tokio::spawn(async move {
                    let _permit = permit;
                    // A stranger is refused inside the handshake; this only fails for them.
                    let Ok(conn) = incoming.await else { return };
                    let Some(fingerprint) = peer_fingerprint(&conn) else { return };
                    // Only reachable while pairing: a device nobody knows. Atomically consume
                    // pairing mode so only the first unknown device is admitted.
                    let mut held = None;
                    let mut fresh = false;
                    if !trust.contains(&fingerprint) {
                        if !trust.take_pairing() {
                            conn.close(CLOSE_REVOKED.into(), b"pairing is no longer open");
                            return;
                        }
                        if confirm.wanted.load(std::sync::atomic::Ordering::Relaxed) {
                            held = Some(confirm.clone());
                        } else {
                            let _ = trust.add(&fingerprint, &conn.remote_address().ip().to_string());
                            fresh = true;
                        }
                    }
                    let second = state.second_device();
                    let lead = if second == SecondDevice::TakeOver {
                        None
                    } else {
                        lead_slot.lock().unwrap().clone().filter(|l| l.is_open() && l.fingerprint != fingerprint)
                    };
                    if let Some(lead) = lead {
                        // Ask the handler whether this device is allowed to join the lead's
                        // session (enforces multi-user isolation in system daemons).
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        let allowed = calls.send(Call::MayJoin(lead.fingerprint.clone(), fingerprint.clone(), tx)).is_ok()
                            && rx.await.unwrap_or(false);
                        if !allowed {
                            conn.close(1u32.into(), b"this device cannot join another user's session");
                            return;
                        }
                        let offered = features.lock().unwrap().clone();
                        let control = second == SecondDevice::Control && !state.supervised_input;
                        match admit(&conn, &fingerprint, &options, &calls, &trust, &state, offered, held, fresh, Some(control)).await {
                            Ok(adm) => {
                                let gate = Gate::new(&state, &conn, adm.fingerprint.clone(), Some(lead.gate.clone()));
                                let _end_input = input::EndDevice(&gate, Some(&calls));
                                let address = conn.remote_address().to_string();
                                let record = |event: ConnectionEvent| {
                                    state.log.append(&event);
                                    if event.event != "left" {
                                        let _ = calls.send(Call::Notice(event));
                                    }
                                };
                                if let Err((_, e)) = join::serve(&conn, adm.send, adm.recv, &lead, control, adm.name.trim().to_owned(), &adm.decoders, adm.parity, &calls, gate.clone(), address, &record).await {
                                    if conn.close_reason().is_none() {
                                        conn.close(1u32.into(), format!("{e:#}").as_bytes());
                                    }
                                }
                            }
                            Err(e) => {
                                if conn.close_reason().is_none() {
                                    conn.close(1u32.into(), format!("{e:#}").as_bytes());
                                }
                            }
                        }
                        return;
                    }
                    // Complete greeting, pairing confirmation, protocol check, and 2FA *before*
                    // displacing the active session so an unauthenticated or locked-out device
                    // can never terminate the active owner's session.
                    let offered = features.lock().unwrap().clone();
                    match admit(&conn, &fingerprint, &options, &calls, &trust, &state, offered, held, fresh, None).await {
                        Ok(adm) => {
                            let _ = admitted_tx.send(adm);
                        }
                        Err(e) => {
                            if conn.close_reason().is_none() {
                                conn.close(1u32.into(), format!("{e:#}").as_bytes());
                            }
                        }
                    }
                });
            }
            Some(adm) = admitted_rx.recv() => {
                // Revoked while authenticating: do not displace the active session.
                if !trust.contains(&adm.fingerprint) {
                    adm.conn.close(CLOSE_REVOKED.into(), b"this device is no longer trusted here");
                    continue;
                }
                // The newest authenticated client takes over. The old session is closed and left
                // to finish by itself, so the handler hears `left` for it exactly once, and
                // before the new `connected`.
                if let Some((old, old_conn)) = current.take() {
                    old_conn.close(0u32.into(), b"another device took over");
                    let _ = old.await;
                }
                let (options, calls, current_link, lead_slot, who, state) = (options.clone(), calls.clone(), current_link.clone(), lead_slot.clone(), who.clone(), state.clone());
                let session_conn = adm.conn.clone();
                let gate = Gate::new(&state, &adm.conn, adm.fingerprint.clone(), None);
                *who.lock().unwrap() = Some(gate.clone());
                current = Some((tokio::spawn(async move {
                    let conn = adm.conn.clone();
                    let started = serve_admitted(adm, gate, &options, &calls, &current_link, &lead_slot, &state).await;
                    {
                        let mut who = who.lock().unwrap();
                        if who.as_ref().is_some_and(|g| g.conn.stable_id() == conn.stable_id()) {
                            who.take();
                        }
                    }
                    match started {
                        // The handler was told about this client, so it is told when it goes.
                        Ok(true) | Err((true, _)) => {
                            let _ = calls.send(Call::Left);
                            current_link.lock().unwrap().take();
                        }
                        _ => {}
                    }
                    if let Err((_, e)) = started {
                        if conn.close_reason().is_none() {
                            conn.close(1u32.into(), format!("{e:#}").as_bytes());
                        }
                    }
                }), session_conn));
            }
        }
    }
}

/// Ends when a device that began waiting at `since` has waited the host's `approver_wait` with
/// nobody having asked [`Host::pending`] since; never, when that is off or somebody did.
async fn nobody_asks(confirm: &Confirm, since: Instant) {
    let wait = Duration::from_millis(confirm.approver_wait.load(std::sync::atomic::Ordering::Relaxed));
    if wait.is_zero() {
        return std::future::pending().await;
    }
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let looked = confirm.last_look.lock().unwrap().is_some_and(|l| l >= since);
        if looked {
            return std::future::pending().await;
        }
        if since.elapsed() >= wait {
            return;
        }
    }
}

/// The second factor's turn at admission: wait for `second_factor` messages from the client until
/// one is right (and then go on), or too many are wrong (error `second_factor`, the device refused
/// for 10 minutes), or the time is up (a client that doesn't know the message never answers).
async fn ask_second_factor(send: &mut remoteman_transport::SendStream, recv: &mut RecvStream, state: &State, fingerprint: &str, name: &str, address: &str, record: &(dyn Fn(ConnectionEvent) + Sync)) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(state.factor_wait.load(std::sync::atomic::Ordering::Relaxed));
    let fail = |code: &str, message: &str, event: &str| {
        let mut e = ConnectionEvent::new(event, name, fingerprint, address);
        e.reason = message.into();
        record(e);
        Message::Error { code: code.into(), message: message.into() }
    };
    loop {
        let message = match tokio::time::timeout_at(deadline, read_message(recv)).await {
            Err(_) => {
                let error = fail("second_factor", "This computer asks for a code from an authenticator app; update remoteman", "refused");
                let _ = write_message(send, &error).await;
                let _ = send.finish();
                tokio::time::sleep(Duration::from_millis(200)).await;
                bail!("no second-factor code came in time");
            }
            Ok(m) => m?.context("the client left before giving a code")?,
        };
        let Message::SecondFactor { code, remember } = message else { continue };
        match state.factor.check(fingerprint, &code, remember, second_factor::now()) {
            Check::Right => {
                record(ConnectionEvent::new("second_factor_ok", name, fingerprint, address));
                return Ok(());
            }
            Check::Wrong(left) => {
                record(ConnectionEvent::new("second_factor_wrong", name, fingerprint, address));
                write_message(send, &Message::SecondFactorWrong { left }).await?;
            }
            Check::Refused => {
                let error = fail("second_factor", "Too many wrong codes. Try again in 10 minutes.", "second_factor_wrong");
                let _ = write_message(send, &error).await;
                let _ = send.finish();
                tokio::time::sleep(Duration::from_millis(200)).await;
                bail!("too many wrong second-factor codes");
            }
        }
    }
}

/// Writes the `left` line of the connection log when a session ends, however it ends.
pub(crate) struct LeftLog {
    state: Arc<State>,
    conn: Connection,
    name: String,
    fingerprint: String,
    address: String,
    since: Instant,
    joined: bool,
}

impl LeftLog {
    pub(crate) fn new(state: Arc<State>, conn: Connection, name: String, fingerprint: String, address: String, joined: bool) -> Self {
        Self { state, conn, name, fingerprint, address, since: Instant::now(), joined }
    }
}

impl Drop for LeftLog {
    fn drop(&mut self) {
        let mut event = ConnectionEvent::new("left", &self.name, &self.fingerprint, &self.address);
        event.duration = Some(self.since.elapsed().as_secs());
        event.joined = self.joined;
        if let Some(reason) = self.conn.close_reason() {
            event.reason = reason.to_string();
        }
        self.state.log.append(&event);
    }
}

/// Waits until no more than `behind` bytes of datagrams are queued for the client and not yet
/// sent. The video is handed over a frame at a time, each once the queue is down to about the
/// frame before it, so what waits in the queue is a frame or two, however slow the link. While
/// this waits the frames wait in the channel, and the encoder is held back and skips frames
/// before encoding. Without it the queue (32 MiB) could hold seconds of picture on a link
/// slower than the bitrate, and once full, sound and the cursor (sent with `send_datagram`)
/// pushed out queued pieces of frames.
pub(crate) async fn wait_to_send(conn: &Connection, behind: usize) -> Result<()> {
    // quinn counts some bookkeeping with each datagram queued, and some more always.
    const SLACK: usize = 16 << 10;
    let queued = || remoteman_transport::DATAGRAM_SEND_BUFFER.saturating_sub(conn.datagram_send_buffer_space());
    while queued() > behind + SLACK {
        if let Some(reason) = conn.close_reason() {
            bail!("{reason}");
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    Ok(())
}

/// A frame that nothing has followed for this long is sent once more. On a desktop where
/// nothing moves no later frame comes, and a later frame is the only way a client notices that
/// one went missing: without this, whatever the network lost of the last frame before the
/// picture went still was never shown. A client that has the frame drops the copy unseen.
const REPEAT_AFTER: Duration = Duration::from_millis(100);

/// One client's session. The flag in the result says whether the handler's `connected` ran (and
/// so whether `left` is owed).
/// A device's control stream and its first message.
type Greeted = (remoteman_transport::SendStream, RecvStream, Message);

/// Take the device's control stream and read its first message.
async fn greet(conn: &Connection) -> Result<Greeted> {
    let (send, mut recv) = conn.accept_bi().await.context("control stream")?;
    let hello = read_message(&mut recv).await?.context("the first message wasn't client_hello")?;
    Ok((send, recv, hello))
}

/// Hold a new device for the owner's word: it is told to wait (and can show the code), and is
/// trusted only after a yes. Anything else is said to it, written down, and its connection closed.
async fn confirm_held(conn: &Connection, confirm: &Confirm, fingerprint: &str, name: &str, send: &mut remoteman_transport::SendStream, trust: &Trust, record: &(dyn Fn(ConnectionEvent) + Sync)) -> Result<()> {
    let address = conn.remote_address().to_string();
    let device = PendingDevice { name: name.to_owned(), fingerprint: fingerprint.to_owned(), code: remoteman_transport::pair_code(&confirm.own, fingerprint), seconds: CONFIRM_SECONDS };
    let (answer, answered) = tokio::sync::oneshot::channel::<bool>();
    *confirm.waiting.lock().unwrap() = Some((device, Instant::now(), answer));
    write_message(send, &Message::Pairing { seconds: CONFIRM_SECONDS }).await?;
    // What came of it: the owner's word, or why there was none.
    enum Outcome {
        Said(bool),
        Late,
        Nobody,
        Gone,
    }
    let outcome = tokio::select! {
        said = tokio::time::timeout(Duration::from_secs(CONFIRM_SECONDS as u64), answered) => match said { Ok(Ok(yes)) => Outcome::Said(yes), Ok(Err(_)) => Outcome::Said(false), Err(_) => Outcome::Late },
        _ = conn.closed() => Outcome::Gone,
        _ = nobody_asks(confirm, Instant::now()) => Outcome::Nobody,
    };
    // Whatever came of it, nobody is waiting any more (unless a newer device already is).
    {
        let mut waiting = confirm.waiting.lock().unwrap();
        if waiting.as_ref().is_some_and(|(d, _, _)| d.fingerprint == fingerprint) {
            waiting.take();
        }
    }
    let message = match outcome {
        Outcome::Said(true) => {
            trust.add(fingerprint, name)?;
            record(ConnectionEvent::new("paired", name, fingerprint, &address));
            return Ok(());
        }
        Outcome::Said(false) => "pairing was declined on the computer",
        Outcome::Nobody => "Nobody is signed in on this PC to accept the device",
        Outcome::Late => "nobody confirmed the pairing on the computer in time",
        // Nobody said no: the device left (or its connection went) while it waited.
        Outcome::Gone => "the device went away before the pairing was confirmed",
    };
    let mut event = ConnectionEvent::new("refused", name, fingerprint, &address);
    event.reason = message.into();
    record(event);
    let _ = write_message(send, &Message::Error { code: "not_paired".into(), message: message.into() }).await;
    let _ = send.finish();
    // (Time for the reason to arrive before the connection goes.)
    tokio::time::sleep(Duration::from_millis(200)).await;
    conn.close(CLOSE_REVOKED.into(), message.as_bytes());
    bail!("a new device was not confirmed")
}

async fn serve_admitted(adm: Admitted, gate: Arc<Gate>, options: &HostOptions, calls: &mpsc::Sender<Call>, current_link: &Mutex<Option<Link>>, lead_slot: &LeadSlot, state: &Arc<State>) -> Result<bool, (bool, anyhow::Error)> {
    let Admitted { conn, fingerprint, mut send, mut recv, name, display, decoders, cursor, unlock, way_in, parity, frame_timing, input_mode, absolute_motion, button_at, pointer_curve, click_feedback } = adm;
    let conn = &conn;
    let no = |e: anyhow::Error| (false, e);
    let address = conn.remote_address().to_string();
    // Writes the event to the log and tells the handler (which may show a notice).
    let record = |event: ConnectionEvent| {
        state.log.append(&event);
        if event.event != "left" {
            let _ = calls.send(Call::Notice(event));
        }
    };
    let clock = Instant::now();
    // A completed or cancelled serve may still have a stream reader in a
    // synchronous parse, even when QUIC hasn't signalled closure yet.
    let _end_input = input::EndDevice(&gate, None);
    let motion = (input_mode >= InputMode::Motion).then(|| Arc::new(AtomicU64::new(0)));

    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<Out>(4);
    let (cursor_tx, mut cursor_rx) = tokio::sync::mpsc::unbounded_channel::<CursorMsg>();
    let cursor_epoch = motion.as_ref().map(|_| Arc::new(AtomicU32::new(1)));
    let preview = (input_mode >= InputMode::Ordered).then(|| Arc::new(OrderedInput {
        receiver: Mutex::default(),
        motion: motion.clone(),
        absolute: absolute_motion,
        button_at,
        clicks: motion.as_ref().zip(cursor_epoch.as_ref()).filter(|_| click_feedback).map(|(progress, epoch)| Arc::new(ClickSink {
            cursor: cursor_tx.downgrade(), motion: progress.clone(), epoch: epoch.clone(),
            probe: std::env::var("RM_CURSOR_PROBE").as_deref() == Ok("1"),
        })),
    }));
    let input = InputConfig { input_mode, absolute_motion, button_at, pointer_curve, click_feedback };
    let link = Link {
        frames: frame_tx, cursor: cursor_tx, clock, frame_timing, second: false, input, motion, cursor_epoch: cursor_epoch.clone(),
        #[cfg(unix)]
        feedback: None,
    };
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let client_name = name.trim().to_owned();
    #[cfg(target_os = "linux")]
    let frame_clock_us = frame_timing.then(|| {
        // Read `link.now_us()` first so any preemption pushes the agent origin later rather
        // than ahead of this clock, preserving `encode_end_us <= send_us`.
        let elapsed = link.now_us();
        monotonic_us().saturating_sub(elapsed)
    });
    #[cfg(not(target_os = "linux"))]
    let frame_clock_us = None;
    let info = ClientInfo { name, fingerprint, display, decoders, cursor, unlock, attach_only: way_in.as_deref() == Some("attach"), logged_in_here: false, frame_clock_us };
    // Reachable through `Host::link` before the handler hears of the client, so nothing it
    // sends from the start is lost.
    *current_link.lock().unwrap() = Some(link.clone());
    let _input = input::Session::open(state, &gate, |rx| {
        calls.send(Call::Connected(info, link, reply_tx, rx)).is_ok()
    }).context("the host is shutting down").map_err(no)?;
    let accept = match reply_rx.await {
        Ok(Ok(a)) => a,
        Ok(Err(message)) => {
            current_link.lock().unwrap().take();
            // A handler that says "locked: ..." means the client may try again with its
            // user's password in the hello; one that says "logging in: ..." means the
            // computer is getting its user's session ready and the client should simply try
            // again in a few seconds; anything else is a plain failure.
            let (code, said) = if let Some(said) = message.strip_prefix("locked: ") {
                ("locked", said)
            } else if let Some(said) = message.strip_prefix("logging in: ") {
                ("logging_in", said)
            } else {
                ("failed", message.as_str())
            };
            let _ = write_message(&mut send, &Message::Error { code: code.into(), message: said.to_owned() }).await;
            let mut event = ConnectionEvent::new("refused", &client_name, &gate.fingerprint, &address);
            event.reason = message.clone();
            record(event);
            // The handler refused, so it holds nothing for this client.
            return Err(no(anyhow::anyhow!(message)));
        }
        Err(_) => return Err(no(anyhow::anyhow!("the host is shutting down"))),
    };
    record(ConnectionEvent::new("connected", &client_name, &gate.fingerprint, &address));
    // However this session ends, it is logged once as having left.
    let _left = LeftLog::new(state.clone(), conn.clone(), client_name, gate.fingerprint.clone(), address.clone(), false);
    let yes = |e: anyhow::Error| (true, e);
    // Counts up each time the picture starts afresh.
    let (announced, mut streams_sent) = tokio::sync::watch::channel(1u16);
    let now = || *announced.borrow();
    let first_stream = Message::Stream { epoch: now(), mode: accept.mode, width: accept.width, height: accept.height, refresh: accept.refresh, colour: accept.colour, index: 0, sdr_white: accept.sdr_white, peak: accept.peak };
    write_message(&mut send, &first_stream).await.map_err(yes)?;
    // From here devices may join this session; it ends for them when it ends.
    let lead = Arc::new(Lead::new(gate.clone(), first_stream, clock));
    *lead_slot.lock().unwrap() = Some(lead.clone());
    let _lead_end = LeadEnd { lead: lead.clone(), slot: lead_slot.clone() };
    // Three things write to the control stream: answers to the client, cursor shapes, and a
    // new stream description when the picture starts afresh.
    let send = tokio::sync::Mutex::new(send);

    let drop_one_in = options.test_drop_one_in.filter(|n| *n > 1);
    // The number of the last frame sent that the client can restart from, plus one.
    let answer = std::sync::atomic::AtomicU32::new(0);
    let video = async {
        let mut number = 0u32;
        let mut sent = 0u32;
        // The second display's picture: how often it has started afresh, and its frame count.
        let (mut epoch2, mut number2) = (0u16, 0u32);
        // The last frame sent of each picture, and when it goes out once more if nothing has
        // followed it (see `REPEAT_AFTER`).
        // With the datagram size it was cut for: the copy is cut the same way, so that it fits the pieces
        // the client already holds, and goes only while datagrams of that size are still taken
        // (the limit grows in a connection's first moments, and can shrink on a bad path).
        let mut last: [Option<(Frame, u16, u32, tokio::time::Instant, usize)>; 2] = [None, None];
        // The size of the frame handed over last: the next waits until the queue is down to it.
        let mut behind = 0usize;
        // How long each frame of the last second took here, from its capture to its last piece
        // handed to the network; the client is told the median once a second (`Status`).
        let mut took: Vec<u32> = Vec::new();
        let mut took_said = tokio::time::Instant::now();
        loop {
            let due = last.iter().flatten().map(|l| l.3).min();
            let out = match due {
                Some(due) => match tokio::time::timeout_at(due, frame_rx.recv()).await {
                    Ok(out) => out,
                    Err(_) => {
                        let max = conn.max_datagram_size().context("the client doesn't take datagrams")?;
                        for (index, slot) in last.iter_mut().enumerate() {
                            if slot.as_ref().is_some_and(|l| l.3 <= tokio::time::Instant::now()) {
                                let (f, epoch, number, _, cut) = slot.take().unwrap();
                                if cut > max {
                                    continue;
                                }
                                let kind = if index == 0 { remoteman_proto::video::KIND_VIDEO } else { remoteman_proto::video::KIND_VIDEO2 };
                                wait_to_send(conn, behind).await?;
                                behind = f.data.len();
                                for d in remoteman_proto::video::fragment_as(kind, &f.data, f.key, f.recovery, epoch, number, f.capture_us, cut) {
                                    conn.send_datagram_wait(d.into()).await?;
                                }
                            }
                        }
                        continue;
                    }
                },
                None => frame_rx.recv().await,
            };
            let Some(out) = out else { break };
            let f = match out {
                Out::Second(second) => {
                    match *second {
                        Out::Restart(a) => {
                            epoch2 = epoch2.wrapping_add(1);
                            number2 = 0;
                            last[1] = None;
                            let m = Message::Stream { epoch: epoch2, mode: a.mode, width: a.width, height: a.height, refresh: a.refresh, colour: a.colour, index: 1, sdr_white: a.sdr_white, peak: a.peak };
                            write_message(&mut *send.lock().await, &m).await?;
                        }
                        Out::Frame(f) => {
                            wait_to_send(conn, behind).await?;
                            behind = f.data.len();
                            let max = conn.max_datagram_size().context("the client doesn't take datagrams")?;
                            for d in remoteman_proto::video::fragment_as(remoteman_proto::video::KIND_VIDEO2, &f.data, f.key, f.recovery, epoch2, number2, f.capture_us, max) {
                                conn.send_datagram_wait(d.into()).await?;
                            }
                            last[1] = Some((f, epoch2, number2, tokio::time::Instant::now() + REPEAT_AFTER, max));
                            number2 = number2.wrapping_add(1);
                        }
                        Out::Second(_) => {}
                    }
                    continue;
                }
                Out::Frame(f) => f,
                Out::Restart(a) => {
                    let next = now().wrapping_add(1);
                    number = 0;
                    answer.store(0, std::sync::atomic::Ordering::Relaxed);
                    last[0] = None;
                    let m = Message::Stream { epoch: next, mode: a.mode, width: a.width, height: a.height, refresh: a.refresh, colour: a.colour, index: 0, sdr_white: a.sdr_white, peak: a.peak };
                    lead.restart(&m);
                    write_message(&mut *send.lock().await, &m).await?;
                    announced.send_replace(next);
                    continue;
                }
            };
            let frame_epoch = now();
            lead.frame(&f.data, f.key, f.capture_us, frame_epoch, number);
            wait_to_send(conn, behind).await?;
            behind = f.data.len();
            let max = conn.max_datagram_size().context("the client doesn't take datagrams")?;
            // With parity the data is cut a little smaller, and a copy sent later is cut so too.
            let (datagrams, cut) = if parity {
                (remoteman_proto::video::fragment_with_parity(&f.data, f.key, f.recovery, frame_epoch, number, f.capture_us, max, remoteman_proto::video::PARITY_GROUP), remoteman_proto::video::parity_cut(max))
            } else {
                (fragment(&f.data, f.key, f.recovery, frame_epoch, number, f.capture_us, max), max)
            };
            if frame_timing && let Some(encode) = &f.encode_us {
                let send_us = clock.elapsed().as_micros() as u64;
                if f.capture_us <= encode.start && encode.start <= encode.end && encode.end <= send_us {
                    let timing = FrameTiming {
                        epoch: frame_epoch,
                        number,
                        capture_us: f.capture_us,
                        encode_start_us: encode.start,
                        encode_end_us: encode.end,
                        send_us,
                    };
                    // Try once. Waiting would delay video, and send_datagram could evict queued fragments.
                    tokio::select! {
                        biased;
                        _ = conn.send_datagram_wait(timing.write().into()) => {}
                        _ = std::future::ready(()) => {}
                    }
                }
            }
            for d in datagrams {
                sent = sent.wrapping_add(1);
                if drop_one_in.is_some_and(|n| sent % n == 0) {
                    continue;
                }
                conn.send_datagram_wait(d.into()).await?;
            }
            if f.key || f.recovery {
                answer.store(number.wrapping_add(1), std::sync::atomic::Ordering::Relaxed);
            }
            // (A host that stamps a frame with the time it will be on its own screen, as the
            // Mac's does, can be a little ahead of this clock: that counts as nothing.)
            took.push((clock.elapsed().as_micros() as u64).saturating_sub(f.capture_us).min(u32::MAX as u64) as u32);
            if took_said.elapsed() >= Duration::from_secs(1) {
                took_said = tokio::time::Instant::now();
                let middle = took.len() / 2;
                let (_, median, _) = took.select_nth_unstable(middle);
                write_message(&mut *send.lock().await, &Message::Status { bitrate: None, host_us: Some(*median) }).await?;
                took.clear();
            }
            last[0] = Some((f, frame_epoch, number, tokio::time::Instant::now() + REPEAT_AFTER, cut));
            number = number.wrapping_add(1);
        }
        // The handler dropped its link without the client leaving: nothing more to send.
        std::future::pending::<()>().await;
        anyhow::Ok(())
    };
    let control = async {
        while let Some(m) = read_message(&mut recv).await? {
            match m {
                Message::Keyframe => {
                    let _ = calls.send(Call::Keyframe);
                }
                Message::Lost { first, last, epoch: of } => {
                    // About a picture that has since been replaced: its frame numbers mean
                    // nothing now.
                    if of.is_some_and(|e| e != now()) {
                        continue;
                    }
                    // Said before the last keyframe or recovery point could have reached the
                    // client: that frame is the answer, and a second one would only add a burst.
                    let answered = answer.load(std::sync::atomic::Ordering::Relaxed);
                    if answered == 0 || last >= answered - 1 {
                        let _ = calls.send(Call::Lost(first, last));
                    }
                }
                Message::Ping { id, client_us } => write_message(&mut *send.lock().await, &Message::Pong { id, client_us, host_us: clock.elapsed().as_micros() as u64 }).await?,
                m @ (Message::OutputVolume { .. } | Message::Sound { .. } | Message::Mic { .. } | Message::Camera { .. } | Message::Configure { .. } | Message::Clipboard { .. } | Message::FileResult { .. } | Message::Display { .. } | Message::DisplayKeyframe { .. }) => {
                    // What the device isn't allowed is dropped here, whatever it was told.
                    if message_allowed(&m, &gate.get()) {
                        gate.state.message(calls, m);
                    }
                }
                _ => {}
            }
        }
        anyhow::Ok(())
    };
    let cursor = async {
        // The shape goes on the control stream (it must arrive); the position goes as a
        // datagram (only the newest matters).
        let mut positions = crate::cursor_feedback::Sender::new(cursor_epoch.is_some());
        while let Some(c) = cursor_rx.recv().await {
            match c {
                CursorMsg::Shape(s) => {
                    let m = Message::Cursor { width: s.width, height: s.height, hot_x: s.hot_x, hot_y: s.hot_y, rgba: encode_bytes(&s.rgba) };
                    lead.cursor_shape(&m);
                    write_message(&mut *send.lock().await, &m).await?;
                }
                CursorMsg::MotionRefused => positions.interrupt(Instant::now()),
                CursorMsg::At { x, y, visible, motion, sampled_epoch } => {
                    let epoch = now();
                    // Windows polls again at rest. Discard a queued position
                    // from the previous desktop instead of relabelling it.
                    if sampled_epoch.is_some_and(|sampled| sampled != epoch) { continue; }
                    let at = CursorAt { epoch, visible, x, y };
                    if let Some(w) = positions.sample(at, Instant::now(), motion) {
                        lead.cursor_at(at);
                        let _ = conn.send_datagram(w.into());
                    }
                }
                CursorMsg::Message(m) => {
                    if let Message::CursorClick { epoch, .. } = &m {
                        if !click_feedback || !positions.motion_valid(Instant::now())
                            || !gate.get().input || cursor_epoch.as_ref().is_none_or(|e| e.load(Ordering::Acquire) as u16 != *epoch) {
                            continue;
                        }
                        // A receipt must follow its reliable stream announcement.
                        // A subsequent restart can supersede it while it waits.
                        streams_sent.wait_for(|sent| sent.wrapping_sub(*epoch) < 0x8000).await?;
                        if now() != *epoch { continue; }
                    }
                    if matches!(m, Message::SoundFormat { .. }) {
                        lead.sound_format(&m);
                    }
                    write_message(&mut *send.lock().await, &m).await?
                }
                CursorMsg::Sound(packet) => {
                    let w = packet.write();
                    lead.sound(&w);
                    let _ = conn.send_datagram(w.into());
                }
                CursorMsg::Rumble(pad, large, small) => {
                    let w = media::Rumble { pad, large, small }.write();
                    let _ = conn.send_datagram(w.to_vec().into());
                }
                CursorMsg::Blob { kind, header, content } => {
                    tokio::spawn(blob::send(conn.clone(), kind, header, content));
                }
            }
        }
        std::future::pending::<()>().await;
        anyhow::Ok(())
    };
    // Streams the client opens: its input (the first, which begins with an input event's
    // type) and blobs (which begin with a kind of 0x40 or more). Ended with this session.
    let streams = async {
        let mut readers = tokio::task::JoinSet::new();
        // At most this many pieces of blob content wait for the handler at once.
        let room = Arc::new(tokio::sync::Semaphore::new(32));
        let mut blob_id = 0u32;
        loop {
            while readers.try_join_next().is_some() {}
            let mut stream = conn.accept_uni().await?;
            blob_id = blob_id.wrapping_add(1);
            let (calls, room, id, gate) = (calls.clone(), room.clone(), blob_id, gate.clone());
            let preview = preview.clone();
            // Each stream is read by a task of its own from its very first byte: a stream is
            // announced as soon as a later one carries data, so the input stream can turn up
            // here long before the client has typed anything.
            readers.spawn(async move {
                let mut first = [0u8; 1];
                if stream.read_exact(&mut first).await.is_err() {
                    return;
                }
                if first[0] >= media::BLOB_FIRST {
                    // Only known blob kinds (clipboard, file) are allowed, and only when permitted.
                    let p = gate.get();
                    let allowed = match first[0] {
                        media::BLOB_CLIPBOARD => p.clipboard,
                        media::BLOB_FILE => p.files,
                        _ => false,
                    };
                    if !allowed {
                        let _ = stream.stop(2u32.into());
                        return;
                    }
                    blob::receive(stream, first[0], id, move |event| {
                        let (calls, room) = (calls.clone(), room.clone());
                        async move {
                            let held = room.acquire_owned().await.ok();
                            calls.send(Call::Blob(event, held)).is_ok()
                        }
                    })
                    .await;
                } else {
                    read_input(stream, first[0], &calls, &gate, preview.as_deref()).await;
                }
            });
        }
        #[allow(unreachable_code)]
        anyhow::Ok(())
    };
    // Datagrams the client sends: its microphone, camera, and low-latency gaming input.
    let media_in = async {
        let mut camera = Reassembler::of(media::KIND_CAMERA);
        // After a loss, nothing of the camera is handed on until a keyframe.
        let (mut need_key, mut asked) = (true, None::<Instant>);
        let mut input_dgram = InputDatagramReceiver::default();
        loop {
            let d = conn.read_datagram().await?;
            let recv = if d.first() == Some(&media::KIND_INPUT) { gate.state.input_clock.map(|tick| tick()) } else { None };
            match d.first() {
                Some(&media::KIND_MIC) if !gate.get().mic => {}
                Some(&media::KIND_CAMERA) if !gate.get().camera => {}
                Some(&media::KIND_INPUT) if !gate.get().input => {}
                Some(&media::KIND_MIC) => {
                    if let Ok(packet) = Packet::parse(&d) {
                        let _ = calls.send(Call::Mic(packet));
                    }
                }
                Some(&media::KIND_INPUT) => {
                    if d.get(1) == Some(&media::INPUT_SUB_PREVIEW) {
                        if let Some(order) = &preview {
                            let mut rx = order.receiver.lock().unwrap();
                            if gate.get().input {
                                rx.datagram(&d, order.absolute, order.button_at, |event, id| {
                                    let stamp = gate.state.stamp(&event, "preview", id, recv);
                                    if let Some(delivery) = order.delivery(event, id) {
                                        gate.enqueue(calls, delivery, stamp);
                                    }
                                });
                            }
                        }
                    } else if let Ok(dg) = media::InputDatagram::parse(&d) {
                        for event in input_dgram.apply(dg) {
                            let stamp = gate.state.stamp(&event, "datagram", 0, recv);
                            gate.enqueue(calls, Delivery::Plain(event), stamp);
                        }
                    }
                }
                Some(&media::KIND_CAMERA) => {
                    // The camera switched on again counts as a new epoch, from frame 0.
                    if let Ok((f, _)) = remoteman_proto::video::Fragment::parse_as(media::KIND_CAMERA, &d) {
                        if f.epoch != camera.epoch() {
                            camera.reset(f.epoch);
                            need_key = true;
                        }
                    }
                    let Ok(Some(frame)) = camera.push(&d) else { continue };
                    if camera.take_lost().is_some() {
                        need_key = true;
                    }
                    if need_key && !frame.key {
                        if asked.is_none_or(|t| t.elapsed() > Duration::from_millis(250)) {
                            asked = Some(Instant::now());
                            write_message(&mut *send.lock().await, &Message::CameraKeyframe).await?;
                        }
                        continue;
                    }
                    need_key = false;
                    let _ = calls.send(Call::Camera(frame));
                }
                _ => {}
            }
        }
        #[allow(unreachable_code)]
        anyhow::Ok(())
    };
    let result = tokio::select! {
        r = video => r.context("video"),
        r = control => r.context("control"),
        r = cursor => r.context("cursor"),
        r = streams => r.context("streams"),
        r = media_in => r.context("microphone and camera"),
        _ = conn.closed() => Ok(()),
    };
    // The client leaving ends whichever part was waiting on it; that isn't a failure.
    if conn.close_reason().is_some() { Ok(true) } else { result.map(|()| true).map_err(yes) }
}

/// Hand on every whole event at the front of `buf` and take them out of it. An event that is
/// whole but can't be read (a button this version doesn't know, text that isn't UTF-8) is
/// stepped over: ending here would leave the client with a picture and no input for the rest
/// of its session, and nothing to tell it so. Only a type this version doesn't know at all
/// ends the input, since there is no telling where its event stops (docs/PROTOCOL.md, "Input").
fn take_events(buf: &mut Vec<u8>, mut sink: impl FnMut(Option<Event>)) -> Result<()> {
    let mut at = 0;
    let result = loop {
        match Event::parse(&buf[at..]) {
            Ok(Some((event, used))) => {
                at += used;
                sink(Some(event));
            }
            Ok(None) => break Ok(()),
            Err(e) => match Event::length(&buf[at..]) {
                Some(n) if buf.len() - at >= n => {
                    at += n;
                    sink(None);
                }
                _ => break Err(e.into()),
            },
        }
    };
    buf.drain(..at);
    result
}

/// Reconstructs ordered `Event`s from unreliable client-to-host `InputDatagram`s.
/// Dropped `PointerBy` datagrams are recovered automatically on the next arrival because each
/// datagram carries the cumulative 1/256-pixel displacement; out-of-order datagrams are ignored.
#[derive(Default)]
struct InputDatagramReceiver {
    pointer: [Option<(u32, i64, i64)>; 2],
    last_display: Option<u8>,
    gamepad_seq: [Option<u32>; 4],
}

impl InputDatagramReceiver {
    fn apply(&mut self, dg: media::InputDatagram) -> Vec<Event> {
        let mut out = Vec::new();
        match dg {
            media::InputDatagram::PointerBy { display, seq, cum_dx_q8, cum_dy_q8 } => {
                let Some(slot) = self.pointer.get_mut(display as usize) else { return out };
                let (dx_q8, dy_q8) = match *slot {
                    None => {
                        *slot = Some((seq, cum_dx_q8, cum_dy_q8));
                        (cum_dx_q8, cum_dy_q8)
                    }
                    Some((last_seq, last_dx, last_dy)) => {
                        if !media::seq_is_newer(seq, Some(last_seq)) {
                            return out;
                        }
                        *slot = Some((seq, cum_dx_q8, cum_dy_q8));
                        (cum_dx_q8.wrapping_sub(last_dx), cum_dy_q8.wrapping_sub(last_dy))
                    }
                };
                if dx_q8 != 0 || dy_q8 != 0 {
                    if self.last_display != Some(display) && (display != 0 || self.last_display.is_some()) {
                        out.push(Event::Display(display));
                    }
                    self.last_display = Some(display);
                    out.push(Event::PointerBy { dx: dx_q8 as f32 / 256.0, dy: dy_q8 as f32 / 256.0 });
                }
            }
            media::InputDatagram::Gamepad { pad, flags, seq, buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } => {
                let Some(slot) = self.gamepad_seq.get_mut(pad as usize) else { return out };
                if !media::seq_is_newer(seq, *slot) {
                    return out;
                }
                *slot = Some(seq);
                out.push(Event::Gamepad { pad, flags, buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y });
            }
        }
        out
    }
}

pub(crate) struct ClickSink {
    probe: bool,
    cursor: tokio::sync::mpsc::WeakUnboundedSender<CursorMsg>,
    motion: Arc<AtomicU64>,
    epoch: Arc<AtomicU32>,
}

pub(crate) struct OrderedInput {
    receiver: Mutex<input_preview::Receiver>,
    motion: Option<Arc<AtomicU64>>,
    absolute: bool,
    button_at: bool,
    clicks: Option<Arc<ClickSink>>,
}

// Do not identify keys or buttons, or sample text, touch or game controller input.
// Only the winning transport copy reaches this point.
impl State {
    fn stamp(&self, event: &Event, route: &'static str, seq: u64, recv: Option<i64>) -> Option<InputStamp> {
        let recv = recv?;
        let kind = match event {
            Event::PointerBy { .. } => "rel",
            Event::PointerTo { .. } => "abs",
            Event::Button { down: true, .. } | Event::ButtonAt { down: true, .. } => "button_down",
            Event::Button { down: false, .. } | Event::ButtonAt { down: false, .. } => "button_up",
            Event::Key { down: true, .. } => "key_down",
            Event::Key { down: false, .. } => "key_up",
            // Preserve the usual timing CSV. A supervised input window also
            // needs to reject wheel deltas queued before local consent.
            Event::Scroll { .. } if self.supervised_input => "scroll",
            _ => return None,
        };
        Some(InputStamp { kind, route, seq, recv, queued: (self.input_clock?)(), dequeued: 0 })
    }
}

impl OrderedInput {
    fn delivery(&self, event: Event, id: u64) -> Option<Delivery> {
        if let Event::ButtonAt { x, y, button, down } = event {
            if !self.button_at || !self.absolute {
                return None;
            }
            return Some(Delivery::ButtonAt {
                x, y, button, down, id, progress: self.motion.clone()?,
                receipt: if down { self.clicks.clone() } else { None },
            });
        }
        let moved = matches!(event, Event::PointerBy { .. }) || (self.absolute && matches!(event, Event::PointerTo { .. }));
        Some(if moved && let Some(progress) = &self.motion {
            Delivery::Motion(event, id, progress.clone())
        } else if let Event::Button { button, down: true } = event && let Some(sink) = &self.clicks {
            Delivery::Click(button, id, sink.clone())
        } else {
            Delivery::Plain(event)
        })
    }
}

pub(crate) async fn read_input(stream: RecvStream, first: u8, calls: &mpsc::Sender<Call>, gate: &Arc<Gate>, preview: Option<&OrderedInput>) {
    if read_events(stream, first, calls, gate, preview).await.is_err() {
        gate.reader_failed();
    }
}

async fn read_events(mut stream: RecvStream, first: u8, calls: &mpsc::Sender<Call>, gate: &Arc<Gate>, preview: Option<&OrderedInput>) -> Result<()> {
    // `first` was read off the stream to see what it was.
    let mut buf = vec![first];
    let mut chunk = [0u8; 4096];
    while let Some(n) = stream.read(&mut chunk).await? {
        let recv = gate.state.input_clock.map(|tick| tick());
        buf.extend_from_slice(&chunk[..n]);
        let mut gone = false;
        // A view-only device's events (of every kind) are read and thrown away.
        let mut rx = preview.map(|p| (p, p.receiver.lock().unwrap()));
        let input = gate.get().input;
        take_events(&mut buf, |event| {
            if rx.as_mut().is_some_and(|(_, rx)| !rx.stream()) || !input { return; }
            let Some(event) = event else { return };
            let id = rx.as_ref().map_or(0, |(_, rx)| rx.position());
            let stamp = gate.state.stamp(&event, "stream", id, recv);
            let delivery = match &rx {
                Some((order, _)) => order.delivery(event, id),
                None if matches!(event, Event::ButtonAt { .. }) => return,
                None => Some(Delivery::Plain(event)),
            };
            if let Some(delivery) = delivery {
                gone |= !gate.enqueue(calls, delivery, stamp);
            }
        })?;
        if gone {
            bail!("the host is shutting down");
        }
    }
    // A supervised device must stop renewing holds as soon as the reliable
    // input stream ends, even if the QUIC connection stays open.
    if gate.state.supervised_input {
        bail!("input stream ended");
    }
    // The input stream closing isn't the session ending: wait for the connection to say so.
    std::future::pending::<()>().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoteman_proto::input::Button;

    #[test]
    fn button_at_needs_an_explicit_offer_and_negotiated_absolute_motion() {
        let mut options = HostOptions {
            input_mode: InputMode::Clicks,
            listen: "127.0.0.1:0".parse().unwrap(), state: PathBuf::new(), name: String::new(),
            os: "windows".into(), features: vec!["input".into(), "cursor".into()],
            pair: false, test_drop_one_in: None, wan_relay: None,
        };
        let mut offered = with_parity(options.features.clone());
        offered.push(input_preview::BUTTON_AT.into());
        let check = |options: &HostOptions, absolute, expected| {
            let mut hello = offered.clone();
            assert_eq!(negotiate_button_at(&mut hello, options, absolute), expected);
            assert_eq!(hello.iter().any(|f| f == input_preview::BUTTON_AT), expected);
            assert!(hello.iter().any(|f| f == "input_datagram"));
        };
        check(&options, true, false);
        options.features.push(input_preview::BUTTON_AT.into());
        check(&options, false, false);
        check(&options, true, true);
        options.os = "linux".into();
        check(&options, true, true);
        check(&options, false, false);
    }

    #[test]
    fn skipped_button_at_records_still_take_one_stream_id_each() {
        let mut order = OrderedInput {
            receiver: Mutex::default(), motion: Some(Arc::new(AtomicU64::new(0))),
            absolute: true, button_at: false, clicks: None,
        };
        let press = Event::ButtonAt { x: 0.25, y: 0.5, button: Button::Left, down: true };
        let mut buf = vec![];
        press.write(&mut buf);
        buf[10] = 2;
        press.write(&mut buf);
        Event::PointerTo { x: 0.5, y: 0.25 }.write(&mut buf);
        let mut rx = order.receiver.lock().unwrap();
        let mut deliveries = vec![];
        take_events(&mut buf, |event| {
            assert!(rx.stream());
            deliveries.extend(event.and_then(|e| order.delivery(e, rx.position())));
        }).unwrap();
        assert!(matches!(deliveries.as_slice(), [Delivery::Motion(_, 3, _)]));
        drop(rx);
        order.button_at = true;
        order.absolute = false;
        assert!(order.delivery(press, 4).is_none());
    }

    #[test]
    fn button_at_publishes_one_motion_and_only_acknowledges_a_requested_down() {
        struct Desk {
            link: Link,
            calls: Vec<(bool, Option<bool>)>,
            wakes: Vec<u64>,
        }
        impl HostHandler for Desk {
            fn connected(&mut self, _: &ClientInfo, _: Link) -> Result<Accept, String> { unreachable!() }
            fn keyframe(&mut self) {}
            fn left(&mut self) {}
            fn input(&mut self, _: Event) { panic!("split button delivery") }
            fn button_at(&mut self, x: f32, y: f32, button: Button, down: bool, receipt: Option<bool>) -> Option<ClickSample> {
                assert_eq!((x, y, button), (0.25, 0.5, Button::Right));
                assert_eq!(self.link.cursor_motion(), None);
                self.calls.push((down, receipt));
                Some(ClickSample { before: Some([0.75, 0.5]), after: [x, y] })
            }
            fn pointer_moved(&mut self) {
                self.wakes.push(self.link.cursor_motion().unwrap());
            }
        }
        let (mut link, mut end) = Link::pipe(0);
        let progress = Arc::new(AtomicU64::new(0));
        link.motion = Some(progress.clone());
        let mut order = OrderedInput {
            receiver: Mutex::default(), motion: Some(progress.clone()), absolute: true, button_at: true,
            clicks: Some(Arc::new(ClickSink {
                probe: true, cursor: link.cursor.downgrade(), motion: progress, epoch: Arc::new(AtomicU32::new(7)),
            })),
        };
        let mut desk = Desk { link, calls: vec![], wakes: vec![] };
        for (id, down) in [(1, true), (2, false), (3, true)] {
            if id == 3 { order.clicks = None; }
            let event = Event::ButtonAt { x: 0.25, y: 0.5, button: Button::Right, down };
            order.delivery(event, id).unwrap().dispatch(&mut desk as &mut dyn HostHandler, None, None).unwrap();
        }
        assert_eq!(desk.calls, [(true, Some(true)), (false, None), (true, None)]);
        assert_eq!(desk.wakes, [1, 2, 3]);
        assert!(matches!(end.cursor.try_recv(), Ok(CursorMsg::Message(Message::CursorClick {
            epoch: 7, click: 1, motion: 1, x: 0.25, y: 0.5, before: Some([0.75, 0.5]),
        }))));
        assert!(end.cursor.try_recv().is_err());
    }

    #[test]
    fn absolute_motion_refusal_only_interrupts_numbered_input() {
        let (mut link, mut end) = Link::pipe(0);
        let progress = Arc::new(AtomicU64::new(1));
        link.motion = Some(progress.clone());
        link.motion_refused();
        assert!(end.cursor.try_recv().is_err());
        progress.store(u64::MAX, Ordering::SeqCst);
        link.motion_refused();
        assert!(matches!(end.cursor.try_recv(), Ok(CursorMsg::MotionRefused)));
    }

    #[test]
    fn absolute_motion_requires_opt_in_and_shares_relative_progress() {
        let progress = Arc::new(AtomicU64::new(0));
        let mut order = OrderedInput {
            receiver: Mutex::default(), motion: Some(progress.clone()), absolute: false, button_at: false, clicks: None,
        };
        let absolute = Event::PointerTo { x: 0.25, y: 0.5 };
        assert!(matches!(order.delivery(absolute.clone(), 1), Some(Delivery::Plain(_))));
        assert!(matches!(order.delivery(Event::PointerBy { dx: 1., dy: 0. }, 2),
            Some(Delivery::Motion(_, 2, id)) if Arc::ptr_eq(&id, &progress)));
        order.absolute = true;
        assert!(matches!(order.delivery(absolute.clone(), 3),
            Some(Delivery::Motion(_, 3, id)) if Arc::ptr_eq(&id, &progress)));
        order.motion = None;
        assert!(matches!(order.delivery(absolute, 4), Some(Delivery::Plain(_))));
    }

    #[test]
    fn frame_timing_is_optional_and_matches_the_primary_frame() -> Result<()> {
        use remoteman_proto::video::Fragment;
        use remoteman_transport::{Expect, connect};

        const MODE: Mode = Mode { codec: crate::Codec::Hevc, chroma: crate::Chroma::C420, depth: 8 };
        const FLAGS: [(bool, bool); 3] = [(true, false), (false, true), (false, false)];
        struct Desk;
        impl HostHandler for Desk {
            fn connected(&mut self, _: &ClientInfo, link: Link) -> Result<Accept, String> {
                for (i, (key, recovery)) in FLAGS.into_iter().enumerate() {
                    let start = link.now_us();
                    link.send_frame_with_timing(&[i as u8], key, recovery, i as u64, Some(start..link.now_us()));
                }
                link.send_frame(b"untimed", false, link.now_us());
                Ok(Accept { mode: MODE, width: 640, height: 480, refresh: 60, colour: "bt709".into(), sdr_white: 0, peak: 0 })
            }
            fn keyframe(&mut self) {}
            fn input(&mut self, _: Event) {}
            fn left(&mut self) {}
        }

        for frame_timing in [false, true] {
            let dir = tempfile::tempdir()?;
            let host = Host::start(HostOptions {
                listen: "127.0.0.1:0".parse()?, state: dir.path().into(), name: "test".into(), os: "test".into(),
                features: vec!["video".into()], pair: true, input_mode: InputMode::Legacy, test_drop_one_in: None, wan_relay: None,
            }, Desk)?;
            host.runtime.as_ref().unwrap().block_on(async {
                let (_endpoint, conn, _) = connect(host.address, &Identity::generate()?, Expect::Anyone).await?;
                let (mut send, _recv) = conn.open_bi().await?;
                write_message(&mut send, &Message::ClientHello {
                    proto: crate::PROTO, name: "viewer".into(), decoders: vec![MODE], cursor: false,
                    display: Display { width: 640, height: 480, scale: 1.0, refresh: 60, placement: Default::default(), hdr: false, headroom: 0.0 },
                    unlock: None, way_in: None, parity: false, frame_timing,
                    input_preview: false, cursor_motion: false, cursor_absolute: false, cursor_click: false, pointer_curve: false,
                }).await?;
                let next = || tokio::time::timeout(Duration::from_secs(2), conn.read_datagram());
                for (i, flags) in FLAGS.into_iter().enumerate() {
                    if frame_timing {
                        let t = FrameTiming::parse(&next().await??)?;
                        assert_eq!((t.epoch, t.number, t.capture_us), (1, i as u32, i as u64));
                    }
                    let (f, _) = Fragment::parse(&next().await??)?;
                    assert_eq!((f.epoch, f.frame, f.capture_us), (1, i as u32, i as u64));
                    assert_eq!((f.key, f.recovery), flags);
                }
                let d = next().await??;
                assert_eq!(Fragment::parse(&d)?.1, b"untimed");
                anyhow::Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn input_datagram_recovers_dropped_pointer_by_and_ignores_stale() {
        let mut rx = InputDatagramReceiver::default();
        // First datagram: +10.5 px
        let e1 = rx.apply(media::InputDatagram::PointerBy { display: 0, seq: 1, cum_dx_q8: 10 * 256 + 128, cum_dy_q8: -256 });
        assert_eq!(e1, vec![Event::PointerBy { dx: 10.5, dy: -1.0 }]);
        // seq 2 was dropped on Wi-Fi (+5.0 px); seq 3 arrives with cumulative +20.5 px (+10.0 from seq 1)
        let e3 = rx.apply(media::InputDatagram::PointerBy { display: 0, seq: 3, cum_dx_q8: 20 * 256 + 128, cum_dy_q8: 0 });
        assert_eq!(e3, vec![Event::PointerBy { dx: 10.0, dy: 1.0 }]);
        // Late/out-of-order seq 2 is ignored without disturbing total distance
        let e2 = rx.apply(media::InputDatagram::PointerBy { display: 0, seq: 2, cum_dx_q8: 15 * 256 + 128, cum_dy_q8: -128 });
        assert!(e2.is_empty());
        // Gamepad stale datagram is ignored; newer is delivered
        let g2 = rx.apply(media::InputDatagram::Gamepad { pad: 0, flags: 1, seq: 2, buttons: 0, left_trigger: 0.0, right_trigger: 0.5, left_x: 0.25, left_y: 0.0, right_x: 0.0, right_y: 0.0 });
        assert_eq!(g2.len(), 1);
        let g1 = rx.apply(media::InputDatagram::Gamepad { pad: 0, flags: 1, seq: 1, buttons: 0, left_trigger: 0.0, right_trigger: 0.1, left_x: 0.1, left_y: 0.0, right_x: 0.0, right_y: 0.0 });
        assert!(g1.is_empty());
    }

    #[test]
    fn input_goes_on_after_an_event_that_cannot_be_read() {
        let mut buf = Vec::new();
        Event::Key { usage: 4, down: true }.write(&mut buf);
        buf.extend_from_slice(&[3, 9, 1]); // a button this version doesn't know
        buf.extend_from_slice(&[7, 2, 0, 0xff, 0xfe]); // text that isn't UTF-8
        buf.extend_from_slice(&[6, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // a touch phase it doesn't know
        Event::Button { button: Button::Left, down: true }.write(&mut buf);
        buf.extend_from_slice(&[5, 4]); // half a key
        let mut got = Vec::new();
        take_events(&mut buf, |e| got.extend(e)).expect("input ended at an event that could have been stepped over");
        assert_eq!(got, [Event::Key { usage: 4, down: true }, Event::Button { button: Button::Left, down: true }]);
        assert_eq!(buf, [5, 4]);
        // A type nobody knows still ends it: its length can't be known.
        let mut buf = vec![99, 1, 2];
        assert!(take_events(&mut buf, |_| ()).is_err());
    }

    /// The fingerprint is made once and then read back: the same however often it is asked,
    /// and the SHA-256 of the certificate kept where the host keeps it.
    #[test]
    fn fingerprint_is_made_once_and_kept() {
        let state = std::env::temp_dir().join(format!("rm-host-fingerprint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let first = fingerprint(&state).unwrap();
        let again = fingerprint(&state).unwrap();
        assert_eq!(first, again);
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        let cert = std::fs::read(state.join("host").join("cert.der")).unwrap();
        assert_eq!(first, remoteman_transport::fingerprint(&cert));
        std::fs::remove_dir_all(&state).unwrap();
    }
}
