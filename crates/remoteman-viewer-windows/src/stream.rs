//! What the threads share. For as long as the program runs there is one window with its draw
//! thread (`Scene`); a session comes and goes (`Shared`): the core hands its frames to a decode
//! thread, which leaves the newest picture where the draw thread picks it up. As the Linux
//! viewer's `stream.rs`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use anyhow::Result;
use remoteman_core::media::{BLOB_CLIPBOARD, CLIPBOARD_LIMIT, ClipboardHeader, Packet};
use remoteman_core::{BlobEvent, CursorShape, Frame, Handler, Message, Stage, StreamInfo};

use crate::decode::{Decoder, Picture};
use crate::gpu::Gpu;

/// The window, as its threads see it.
#[derive(Default)]
pub struct Scene {
    /// The interface as it was last described, for the draw thread to draw.
    pub frame: Mutex<Option<Arc<crate::ui::Frame>>>,
    /// The session whose picture is shown, if there is one.
    pub session: Mutex<Option<Arc<Shared>>>,
    /// Counts the reasons the draw thread has been given to look again.
    pokes: Mutex<u64>,
    poked: Condvar,
    /// The window's client area in pixels: width in the high half.
    pub client_size: AtomicU64,
    /// This screen shows HDR (Windows has it in HDR mode), and how many times brighter than
    /// SDR white it can go; set by whoever owns the window.
    pub screen_hdr: AtomicBool,
    pub headroom: AtomicU32,
    /// Where this screen puts SDR white and the brightest it goes, in nits, each an f32's bits
    /// (0: not known yet): what an HDR picture is fitted to (`gpu::Light`).
    pub screen_white: AtomicU32,
    pub screen_peak: AtomicU32,
    /// Present each picture as it arrives, with tearing allowed, for a monitor that varies its
    /// refresh to follow (the "Variable refresh rate" switch, in full screen); set by whoever
    /// owns the window. Otherwise at the display's next refresh.
    pub variable_refresh: AtomicBool,
    /// The range of refresh rates the monitor under the window varies within, if it can.
    #[allow(dead_code)]
    pub vrr_range: Mutex<Option<(u32, u32)>>,
    /// Said by the draw thread: DXGI allows presenting with tearing on this device, and the
    /// last picture was presented that way (never so far: see `draw.rs`).
    pub tearing_allowed: AtomicBool,
    pub tearing: AtomicBool,
    /// Said by the draw thread: how an HDR stream is shown: 0 there is none, 1 fitted to this
    /// screen's white and peak in a swap chain in HDR10, 2 tone-mapped to SDR.
    pub hdr_shown: AtomicU8,
    /// The display's refresh rate, for the draw thread's figures (0: not known).
    pub refresh_hz: AtomicU32,
    /// Gaming Mode 2.0 is active: enables low-latency presentation (tearing on supported HWND
    /// swap chains, aggressive newest-wins phase unlock on fixed-refresh displays).
    pub gaming_mode: AtomicBool,
    /// Last completed scanout timestamp from `IDXGISwapChain::GetFrameStatistics::SyncQPCTime`
    /// (0 until available or after a disjoint reset), for periodic Vsync-phase feedback.
    pub last_sync_qpc: AtomicI64,
    /// Display refresh period in microseconds (0: derive from `refresh_hz`).
    pub vsync_period_us: AtomicU32,
    /// For tests (`--watch-vblank`): the draw thread logs how its pictures reach the screen.
    pub measure: AtomicBool,
    /// A panel's scale, x in the high half, each an f32's bits (0: none, a window's own).
    pub panel_scale: AtomicU64,
    /// The window, for waking it from other threads (0 until there is one).
    pub hwnd: AtomicIsize,
    /// Set when it is time to leave.
    pub quit: AtomicBool,
    /// Set to stop the draw thread alone (the engine moves drawing between the app's panel and
    /// its full-screen window); what else watches quit goes on.
    pub stop_draw: AtomicBool,
    /// A picture of the window to save once the frame numbered so has been drawn, and how
    /// many have been saved.
    pub shot: Mutex<Option<(PathBuf, u64)>>,
    pub shots: AtomicU32,
    /// Why drawing stopped, if it has: nothing can be shown then.
    pub failed: Mutex<Option<String>>,
    /// The computer's cursor shape while the draw thread draws it over the picture, where the
    /// session's `cursor_at` says (a captured pointer in the app: `draw.rs`); `None` otherwise.
    /// Set by whoever owns the window.
    pub pointer: Mutex<Option<Arc<remoteman_core::CursorShape>>>,
}

impl Scene {
    /// Have the draw thread look again: there is a new picture or a new interface.
    pub fn poke(&self) {
        *self.pokes.lock().unwrap() += 1;
        self.poked.notify_one();
    }

    /// Wait until poked since `seen` was last brought up to date, but not for ever.
    pub fn wait(&self, seen: &mut u64, at_most: Duration) {
        let mut pokes = self.pokes.lock().unwrap();
        if *pokes == *seen {
            pokes = self.poked.wait_timeout(pokes, at_most).unwrap().0;
        }
        *seen = *pokes;
    }

    /// Have the window (from any thread) look at what has changed.
    pub fn wake_window(&self) {
        crate::window::wake(self.hwnd.load(Ordering::Relaxed));
    }
}

/// What the threads of one session share.
pub struct Shared {
    pub scene: Arc<Scene>,
    /// The newest decoded picture, until the draw thread takes it.
    pub picture: Mutex<Option<Picture>>,
    /// The host's newest cursor shape, until the window takes it.
    pub cursor: Mutex<Option<CursorShape>>,
    /// Whether the host's cursor is on this display at all, and where it last was.
    pub cursor_gone: AtomicBool,
    pub cursor_at: Mutex<(f32, f32)>,
    /// It has moved since the window last looked (for a pointer that is drawn here).
    pub cursor_moved: AtomicBool,
    /// How far connecting has come: a `Stage` as a number.
    pub stage: AtomicU8,
    /// Why the session ended, once it has.
    pub closed: Mutex<Option<String>>,
    /// What is decoding, e.g. "av1 (d3d11va) 1920x1080".
    pub decoder: Mutex<String>,
    /// The stream's size in pixels, once the host has said: 0 until then. Width in the high half.
    pub stream_size: AtomicU64,
    /// The stream is HDR (BT.2020 with PQ), and where its SDR white and peak sit, in nits.
    pub hdr: AtomicBool,
    pub sdr_white: AtomicU32,
    pub peak: AtomicU32,
    pub refresh: AtomicU32,
    /// What the host says it can do, when that changes during the session.
    pub features: Mutex<Option<Vec<String>>>,
    /// What the host says the picture is being encoded at, in bits a second (0: it hasn't said).
    pub bitrate: AtomicU32,
    /// How long a frame takes at the computer from its capture to the network, in microseconds,
    /// as the computer last said (0: it doesn't say), and every frame's age on arrival since
    /// they were last read: the difference of the medians is the network's share.
    pub host_us: AtomicU32,
    pub arrival_ages: Mutex<Vec<u32>>,
    /// The computer is asking its owner about this PC: the code both sides show, and the
    /// seconds its owner has.
    pub pairing: Mutex<Option<(String, u32)>>,
    /// The computer wants a code from an authenticator app: `Some(None)` the first time,
    /// `Some(Some(n))` after a wrong one, with `n` tries left; taken by the window.
    pub second_factor: Mutex<Option<Option<u32>>>,
    /// What was copied on the computer (its kind, `text/plain…` or `image/png`, and its
    /// bytes), until the window puts it on this clipboard.
    pub copies: Mutex<Vec<(String, Vec<u8>)>>,
    /// What the computer said of files sent to it: whether it has them, and where or why not.
    pub results: Mutex<Vec<(bool, String)>>,
    /// What became of files the computer sent, until the window answers it and says so here.
    pub received: Mutex<Vec<remoteman_core::receive::Outcome>>,
    /// Where files from the computer go.
    pub folder: Mutex<PathBuf>,
    /// Plays the computer's sound, while that is on.
    pub sound: Mutex<Option<crate::sound::Player>>,
    /// This PC's microphone and camera, while the computer is lent them (`media.rs`); the
    /// camera's changes of mind, counted; whether the computer was told it is on; and why it
    /// couldn't be opened, until the window says so.
    pub microphone: Mutex<Option<crate::mic::Capture>>,
    pub camera: Mutex<Option<crate::camera::Camera>>,
    pub camera_turn: AtomicU32,
    pub camera_told: AtomicBool,
    pub camera_failed: Mutex<Option<String>>,
    /// The decoder was given frames and gave no picture: the window asks the computer for a
    /// keyframe (nothing was lost on the way, so nothing else will).
    pub stuck: AtomicBool,
    /// The second display's picture and figures, which come as a stream of their own
    /// (`None` in the second display's own).
    pub second: Option<Arc<Shared>>,
    /// The computer took the second display away, or couldn't make it; with why.
    pub second_gone: Mutex<Option<String>>,
    /// Pending gamepad rumble commands from the host, keyed by pad index (0..=3).
    pub rumbles: Mutex<std::collections::BTreeMap<u8, (u8, u8)>>,
    /// Number the clipboard blobs and the files sent.
    pub copy_seq: AtomicU32,
    pub file_seq: AtomicU32,

    // Since the figures were last read:
    pub decoded: AtomicU32,
    pub presented: AtomicU32,
    /// Pictures never shown because a newer one arrived first.
    pub replaced: AtomicU32,
    /// The longest decode, in microseconds.
    pub decode_us_max: AtomicU32,
    /// How fast 4:4:4 is being decoded on the processor (with its upload), in millions of
    /// pixels a second, once there have been enough pictures to say (0: not so, or not yet).
    pub cpu_444_rate: AtomicU32,
    /// The bytes of video that arrived.
    pub bytes: AtomicU64,
    // The newest frame's age when it was decoded and when it had been handed to the swap
    // chain (it is on the glass a refresh or so later), in microseconds (0: not known yet).
    pub age_decoded_us: AtomicU64,
    pub age_presented_us: AtomicU64,
    // Since the start:
    pub decoded_total: AtomicU32,
    pub presented_total: AtomicU32,
    pub replaced_total: AtomicU32,
}

impl Shared {
    fn new(scene: Arc<Scene>, second: Option<Arc<Shared>>) -> Self {
        Self {
            scene,
            second,
            second_gone: Mutex::default(),
            picture: Mutex::default(),
            cursor: Mutex::default(),
            cursor_gone: AtomicBool::default(),
            hdr: AtomicBool::default(),
            sdr_white: AtomicU32::new(203),
            peak: AtomicU32::new(1000),
            cursor_at: Mutex::default(),
            cursor_moved: AtomicBool::default(),
            stage: AtomicU8::default(),
            closed: Mutex::default(),
            decoder: Mutex::default(),
            stream_size: AtomicU64::default(),
            refresh: AtomicU32::default(),
            features: Mutex::default(),
            bitrate: AtomicU32::default(),
            host_us: AtomicU32::default(),
            arrival_ages: Mutex::default(),
            pairing: Mutex::default(),
            second_factor: Mutex::default(),
            copies: Mutex::default(),
            results: Mutex::default(),
            received: Mutex::default(),
            folder: Mutex::default(),
            sound: Mutex::default(),
            microphone: Mutex::default(),
            camera: Mutex::default(),
            camera_turn: AtomicU32::default(),
            camera_told: AtomicBool::default(),
            camera_failed: Mutex::default(),
            stuck: AtomicBool::default(),
            rumbles: Mutex::default(),
            copy_seq: AtomicU32::default(),
            file_seq: AtomicU32::default(),
            decoded: AtomicU32::default(),
            presented: AtomicU32::default(),
            replaced: AtomicU32::default(),
            decode_us_max: AtomicU32::default(),
            cpu_444_rate: AtomicU32::default(),
            bytes: AtomicU64::default(),
            age_decoded_us: AtomicU64::default(),
            age_presented_us: AtomicU64::default(),
            decoded_total: AtomicU32::default(),
            presented_total: AtomicU32::default(),
            replaced_total: AtomicU32::default(),
        }
    }
}

pub fn pack(width: u32, height: u32) -> u64 {
    (width as u64) << 32 | height as u64
}

#[allow(dead_code)]
pub fn pack_scale(x: f32, y: f32) -> u64 {
    ((x.to_bits() as u64) << 32) | y.to_bits() as u64
}

pub fn unpack_scale(v: u64) -> (f32, f32) {
    if v == 0 { (1.0, 1.0) } else { (f32::from_bits((v >> 32) as u32), f32::from_bits(v as u32)) }
}

pub fn unpack(size: u64) -> (u32, u32) {
    ((size >> 32) as u32, size as u32)
}

enum Msg {
    Stream(StreamInfo),
    /// A frame, its age if the clocks have been compared, and when it came to this program.
    Frame(Vec<u8>, Option<i64>, std::time::Instant),
}

pub struct Feed {
    tx: mpsc::SyncSender<Msg>,
    /// To the second display's decoder.
    tx2: mpsc::SyncSender<Msg>,
    shared: Arc<Shared>,
    /// Clipboard blobs on their way in: seq, kind, and what has come.
    arriving: std::collections::HashMap<u32, (u32, String, Vec<u8>)>,
    last_copy_seq: u32,
    files: remoteman_core::receive::Receiver,
    /// Monotonic origin for audio packet arrival timestamps fed to `JitterBuffer`.
    sound_origin: std::time::Instant,
}

impl Feed {
    /// Has the window look at the cursor again; it owns the cursor, so only it may change it.
    fn wake_window(&self) {
        self.shared.scene.wake_window();
    }
}

impl Handler for Feed {
    fn stream(&mut self, info: &StreamInfo) {
        let light = if info.colour == "bt2020-pq" { format!(", SDR white at {} nits, brightest {}", info.sdr_white, info.peak) } else { String::new() };
        say!("stream: {:?} {}x{} at {} Hz, {}{light}", info.mode, info.width, info.height, info.refresh, info.colour);
        self.shared.stream_size.store(pack(info.width, info.height), Ordering::Relaxed);
        self.shared.refresh.store(info.refresh, Ordering::Relaxed);
        self.shared.hdr.store(info.colour == "bt2020-pq", Ordering::Relaxed);
        self.shared.sdr_white.store(info.sdr_white.max(1), Ordering::Relaxed);
        self.shared.peak.store(info.peak.max(1), Ordering::Relaxed);
        self.wake_window();
        let _ = self.tx.send(Msg::Stream(info.clone()));
    }

    fn frame(&mut self, frame: &Frame, age_us: Option<i64>) {
        // Every frame leans on the one before, so none may be skipped here: if the decoder
        // falls behind, this waits, and the loss shows up upstream as a keyframe request.
        self.shared.bytes.fetch_add(frame.data.len() as u64, Ordering::Relaxed);
        if let Some(a) = age_us {
            let mut ages = self.shared.arrival_ages.lock().unwrap();
            if ages.len() < 1024 {
                ages.push(a.clamp(0, u32::MAX as i64) as u32);
            }
        }
        let _ = self.tx.send(Msg::Frame(frame.data.clone(), age_us, std::time::Instant::now()));
    }

    fn stream2(&mut self, info: &StreamInfo) {
        say!("second display: {:?} {}x{} at {} Hz", info.mode, info.width, info.height, info.refresh);
        if let Some(second) = &self.shared.second {
            second.stream_size.store(pack(info.width, info.height), Ordering::Relaxed);
            second.refresh.store(info.refresh, Ordering::Relaxed);
        }
        let _ = self.tx2.send(Msg::Stream(info.clone()));
    }

    fn frame2(&mut self, frame: &Frame, age_us: Option<i64>) {
        let _ = self.tx2.send(Msg::Frame(frame.data.clone(), age_us, std::time::Instant::now()));
    }

    fn stage(&mut self, stage: Stage) {
        self.shared.stage.store(stage as u8, Ordering::Relaxed);
        self.wake_window();
    }

    fn message(&mut self, message: &Message) {
        match message {
            Message::Status { bitrate, host_us } => {
                if let Some(bits) = bitrate {
                    self.shared.bitrate.store(*bits, Ordering::Relaxed);
                }
                if let Some(us) = host_us {
                    self.shared.host_us.store(*us, Ordering::Relaxed);
                }
            }
            Message::Features { features } => {
                *self.shared.features.lock().unwrap() = Some(features.clone());
                self.wake_window();
            }
            Message::Display { index: 1, on: false, message, .. } => {
                *self.shared.second_gone.lock().unwrap() = Some(message.clone());
                self.wake_window();
            }
            Message::FileResult { ok, message, .. } => {
                self.shared.results.lock().unwrap().push((*ok, message.clone()));
                self.wake_window();
            }
            // The computer lost a frame of this PC's camera: the next one is a keyframe.
            Message::CameraKeyframe => {
                if let Some(camera) = self.shared.camera.lock().unwrap().as_ref() {
                    camera.keyframe();
                }
            }
            _ => {}
        }
    }

    fn pairing(&mut self, code: &str, seconds: u32) {
        *self.shared.pairing.lock().unwrap() = Some((code.to_owned(), seconds));
        self.wake_window();
    }

    fn supports_sound_red(&self) -> bool {
        true
    }

    fn sound_with_flags(&mut self, packet: &Packet, flags: u8) {
        if let Some(player) = self.shared.sound.lock().unwrap().as_ref() {
            let is_red = (flags & remoteman_core::media::FLAG_RED) != 0;
            let arrival_us = self.sound_origin.elapsed().as_micros() as u64;
            player.push_packet(packet.seq, packet.start, &packet.data, is_red, arrival_us);
        }
    }

    fn sound(&mut self, packet: &Packet) {
        let flags = if packet.start { remoteman_core::media::FLAG_START } else { 0 };
        self.sound_with_flags(packet, flags);
    }

    fn rumble(&mut self, pad: u8, large: u8, small: u8) {
        self.shared.rumbles.lock().unwrap().insert(pad, (large, small));
        self.wake_window();
    }

    fn blob(&mut self, event: &BlobEvent) {
        let folder = self.shared.folder.lock().unwrap().clone();
        if let Some(outcome) = self.files.blob(event, &folder) {
            self.shared.received.lock().unwrap().push(outcome);
            self.wake_window();
        }
        match event {
            BlobEvent::Open { id, kind, header } if *kind == BLOB_CLIPBOARD => {
                if self.arriving.len() < 8 {
                    if let Ok(h) = serde_json::from_str::<ClipboardHeader>(header) {
                        let fresh = h.seq == 0 || h.seq > self.last_copy_seq;
                        if fresh && h.size <= CLIPBOARD_LIMIT {
                            self.arriving.insert(*id, (h.seq, h.mime, Vec::with_capacity(h.size as usize)));
                        }
                    }
                }
            }
            BlobEvent::Open { .. } => {}
            BlobEvent::Data { id, bytes } => {
                let over = self.arriving.get_mut(id).is_some_and(|copy| {
                    copy.2.extend_from_slice(bytes);
                    copy.2.len() as u64 > CLIPBOARD_LIMIT
                });
                if over {
                    self.arriving.remove(id);
                }
            }
            BlobEvent::Close { id, complete } => {
                if let (Some((seq, mime, bytes)), true) = (self.arriving.remove(id), *complete) {
                    if seq == 0 || seq > self.last_copy_seq {
                        if seq != 0 {
                            self.last_copy_seq = seq;
                        }
                        self.shared.copies.lock().unwrap().push((mime, bytes));
                        self.wake_window();
                    }
                }
            }
        }
    }

    fn cursor_shape(&mut self, shape: &CursorShape) {
        *self.shared.cursor.lock().unwrap() = Some(shape.clone());
        self.wake_window();
    }

    fn cursor_at(&mut self, x: f32, y: f32, visible: bool) {
        *self.shared.cursor_at.lock().unwrap() = (x, y);
        // The window is told of a change of presence, and once of a move it hasn't looked at.
        let moved = !self.shared.cursor_moved.swap(true, Ordering::Relaxed);
        if self.shared.cursor_gone.swap(!visible, Ordering::Relaxed) == visible || moved {
            self.wake_window();
        }
        // The draw thread draws it over the picture: every move is drawn.
        if self.shared.scene.pointer.lock().unwrap().is_some() {
            self.shared.scene.poke();
        }
    }

    fn closed(&mut self, reason: &str) {
        *self.shared.closed.lock().unwrap() = Some(reason.to_owned());
        self.wake_window();
    }
}

/// Start the decode thread; what comes back is handed to `Client::connect`.
pub fn start(gpu: &Gpu, scene: &Arc<Scene>) -> Result<(Arc<Shared>, Feed)> {
    // The second display has a window of its own, so a scene of its own; its decoder waits
    // for a stream that only comes if one is asked for.
    let second = Arc::new(Shared::new(Arc::new(Scene::default()), None));
    let shared = Arc::new(Shared::new(scene.clone(), Some(second.clone())));
    let (tx, rx) = mpsc::sync_channel::<Msg>(8);
    let (tx2, rx2) = mpsc::sync_channel::<Msg>(8);
    for (s, rx, first) in [(shared.clone(), rx, true), (second, rx2, false)] {
        let (gpu, main) = (gpu.clone(), shared.clone());
        std::thread::Builder::new().name("decode".into()).spawn(move || {
            if let Err(e) = decode_loop(&s, &gpu, rx) {
                say!("decoding stopped: {e:#}");
                if first {
                    *s.closed.lock().unwrap() = Some(format!("{e:#}"));
                } else {
                    *main.second_gone.lock().unwrap() = Some(format!("{e:#}"));
                }
                main.scene.wake_window();
            }
        })?;
    }
    Ok((
        shared.clone(),
        Feed {
            tx,
            tx2,
            shared,
            arriving: Default::default(),
            last_copy_seq: 0,
            files: Default::default(),
            sound_origin: std::time::Instant::now(),
        },
    ))
}

fn decode_loop(s: &Shared, gpu: &Gpu, rx: mpsc::Receiver<Msg>) -> Result<()> {
    let mut decoder: Option<Decoder> = None;
    let mut info: Option<StreamInfo> = None;
    // Whether decoder textures may also be sampled: tried once, given up for good if the
    // driver refuses. `REMOTEMAN_SAMPLE=0` starts without, to test the copying path on a card
    // that doesn't need it.
    let mut sampled = std::env::var("REMOTEMAN_SAMPLE").as_deref() != Ok("0");
    let mut first = true;
    // Frames given to the decoder since its last picture, and when the first of them was; how
    // many pictures in a row it gave before that; and when a keyframe was last asked for on
    // its account. As the Linux viewer's.
    let mut barren: (u32, Option<std::time::Instant>) = (0, None);
    let mut in_step = 0u32;
    let mut asked: Option<std::time::Instant> = None;
    // Pictures decoded since `since`, the time they took in all and the longest (with the
    // upload, for pictures decoded on the processor), for a line in the log every few seconds;
    // and the bytes they came in.
    let mut took_all: (u32, u64, u32, std::time::Instant) = (0, 0, 0, std::time::Instant::now());
    let mut bytes_all = 0u64;
    while let Ok(msg) = rx.recv() {
        match msg {
            Msg::Stream(i) => {
                decoder = Some(if crate::decode::mode_in_software(i.mode) { Decoder::software(gpu, i.mode.codec)? } else { Decoder::new(gpu, i.mode.codec, sampled)? });
                first = true;
                info = Some(i);
            }
            Msg::Frame(data, age, arrived) => {
                let (Some(d), Some(i)) = (decoder.as_mut(), info.as_ref()) else { continue };
                let t = std::time::Instant::now();
                let mut decoded = d.decode(&data, age);
                if first && sampled && decoded.is_err() && !crate::decode::mode_in_software(i.mode) {
                    // The card is only asked for its textures at the first frame, a keyframe.
                    // Try that frame again with textures for decoding alone.
                    say!("no decoder textures that can be sampled ({:#}): copying each picture on the GPU instead", decoded.as_ref().err().unwrap());
                    sampled = false;
                    *d = Decoder::new(gpu, i.mode.codec, false)?;
                    decoded = d.decode(&data, age);
                }
                // Once pictures have come, a frame the decoder refuses is not the end: it is
                // counted with the frames that gave nothing, and a keyframe is asked for.
                let decoded = match decoded {
                    Err(e) if !first => {
                        if barren.0 == 0 {
                            say!("decoding: a frame was refused ({e:#})");
                        }
                        None
                    }
                    other => other?,
                };
                let Some(mut picture) = decoded else {
                    barren = (barren.0 + 1, barren.1.or(Some(t)));
                    // A decoder that has been giving a picture for every frame and now gives
                    // none for two has refused a frame (seen with a Mac's stream every 2048
                    // frames). Ask at once; one that never was in step gets half a second.
                    let refused = in_step >= 10 && barren.0 >= 2;
                    let silent = barren.0 >= 3 && barren.1.is_some_and(|since| since.elapsed() > Duration::from_millis(500));
                    if (refused || silent) && asked.is_none_or(|a| a.elapsed() > Duration::from_millis(250)) {
                        s.stuck.store(true, Ordering::Relaxed);
                        s.scene.wake_window();
                        asked = Some(std::time::Instant::now());
                        barren = (0, None);
                        in_step = 0;
                    }
                    continue;
                };
                barren = (0, None);
                in_step = in_step.saturating_add(1);
                if first {
                    first = false;
                    *s.decoder.lock().unwrap() = format!("{} {}x{}", d.name, picture.width, picture.height);
                    say!("decoding: {}", s.decoder.lock().unwrap());
                }
                let took = t.elapsed().as_micros() as u32;
                took_all = (took_all.0 + 1, took_all.1 + took as u64, took_all.2.max(took), took_all.3);
                bytes_all += data.len() as u64;
                if took_all.3.elapsed() >= Duration::from_secs(5) {
                    let (n, all, most, since) = took_all;
                    let pixels = picture.width as u64 * picture.height as u64;
                    let bits_a_pixel = bytes_all as f64 * 8.0 / (pixels * n as u64).max(1) as f64;
                    say!("decoding: {n} pictures in {:.1} s, {:.2} ms each on average, {:.2} at most, {bits_a_pixel:.3} bits a pixel ({})", since.elapsed().as_secs_f64(), all as f64 / n as f64 / 1000.0, most as f64 / 1000.0, s.decoder.lock().unwrap());
                    // Only a busy picture says how fast the processor is: a still desktop
                    // decodes many times faster than one that moves (0.4 bits a pixel is 50
                    // Mbit/s at 1920x1080 and 60 a second).
                    if i.mode.chroma == remoteman_core::Chroma::C444 && crate::decode::on_processor(i.mode) && n >= 60 && bits_a_pixel >= 0.1 {
                        // Pixels a microsecond are millions a second.
                        let rate = (pixels * n as u64 / all.max(1)) as u32;
                        s.cpu_444_rate.store(rate.max(1), Ordering::Relaxed);
                    }
                    took_all = (0, 0, 0, std::time::Instant::now());
                    bytes_all = 0;
                }
                s.decode_us_max.fetch_max(took, Ordering::Relaxed);
                s.decoded.fetch_add(1, Ordering::Relaxed);
                s.decoded_total.fetch_add(1, Ordering::Relaxed);
                picture.age_us = age.map(|a| a.max(0) + took as i64);
                picture.arrived = Some(arrived);
                if let Some(a) = picture.age_us {
                    s.age_decoded_us.store(a as u64, Ordering::Relaxed);
                }
                // The newest picture wins; one the draw thread hasn't taken yet is never seen.
                if s.picture.lock().unwrap().replace(picture).is_some() {
                    s.replaced.fetch_add(1, Ordering::Relaxed);
                    s.replaced_total.fetch_add(1, Ordering::Relaxed);
                }
                s.scene.poke();
            }
        }
    }
    Ok(())
}
