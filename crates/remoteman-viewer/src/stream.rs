//! A running session: the core hands frames to a decode thread, which leaves the newest picture
//! where the window's frame clock picks it up.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::Result;
use remoteman_core::media::{BLOB_CLIPBOARD, BLOB_FILE, CLIPBOARD_LIMIT, ClipboardHeader, FLAG_RED, FLAG_START, FileHeader};
use remoteman_core::{BlobEvent, Client, CursorShape, Display, Frame, Handler, Message, Mode, Options, Packet, StreamInfo};

use crate::decode::{Decoder, Picture};

/// What the window reads.
#[derive(Default)]
pub struct Shared {
    /// The newest decoded picture, until the window takes it.
    pub picture: Mutex<Option<Picture>>,
    /// The host's newest cursor shape, until the window takes it.
    pub cursor: Mutex<Option<CursorShape>>,
    /// Where the host's cursor is now, as fractions of its display, and whether it is on it:
    /// the newest report, until the window takes it.
    pub cursor_at: Mutex<Option<(f32, f32, bool)>>,
    /// Why the session ended, once it has.
    pub closed: Mutex<Option<String>>,
    /// What is decoding, e.g. "av1 (cuda) 2752×2064".
    pub decoder: Mutex<String>,
    pub decoded: AtomicU32,
    /// Frames the core handed over, frames the decoder was given and pictures it gave, since
    /// they were last read for the log.
    pub handed: AtomicU32,
    pub fed: AtomicU32,
    pub pictures: AtomicU32,
    /// The decoder has been given frames for a while and has given no picture: ask the host
    /// for a keyframe (set by the decode thread, taken by the window).
    pub stuck: AtomicBool,
    /// For finding stalls: when the last frame came from the core and the longest wait
    /// between two (microseconds, since last read); when the picture now waiting for the
    /// window was decoded.
    pub last_frame: Mutex<Option<std::time::Instant>>,
    pub frame_gap_max: AtomicU32,
    pub picture_at: Mutex<Option<std::time::Instant>>,
    /// When the frame of the picture now waiting for the window arrived from the core, on
    /// GLib's monotonic clock (microseconds), the clock GTK's frame timings use.
    pub picture_arrived: Mutex<Option<i64>>,
    /// Pictures the window never showed because a newer one arrived first.
    pub replaced: AtomicU32,
    /// The newest frame's age when it was decoded, in microseconds (0: not known yet).
    pub age_us: AtomicU64,
    /// The newest frame's age when it arrived here, in microseconds, and how long a frame
    /// takes at the computer from its capture to the network, as the computer last said
    /// (0: it doesn't say). The difference is the network's share.
    pub arrival_age_us: AtomicU64,
    pub host_us: AtomicU32,
    /// Every frame's age on arrival since they were last read, for the second's median: the
    /// computer's figure is a median too, and one frame's age says little.
    pub arrival_ages: Mutex<Vec<u32>>,
    /// The longest decode (with the copy from the GPU) since it was last read, in microseconds.
    pub decode_us_max: AtomicU32,
    /// Set by the window when GTK refuses a DMA-BUF picture: copy them down from now on.
    pub no_dmabuf: std::sync::atomic::AtomicBool,
    /// The stream's size in pixels and its rate, once the host has said (for the window's bar).
    pub format: Mutex<Option<(u32, u32, u32)>>,
    /// Bytes of video received since it was last read (for the figures).
    pub bytes: AtomicU64,
    /// What plays the computer's sound here, while it is on.
    pub sound: Mutex<Option<remoteman_audio::Player>>,
    /// What records this device's microphone for the computer, while it is on.
    pub microphone: Mutex<Option<remoteman_audio::MicCapture>>,
    /// What reads this device's camera for the computer, while it is on, and how many frames
    /// it has sent.
    pub camera: Mutex<Option<remoteman_camera::Source>>,
    pub camera_frames: AtomicU32,
    /// The computer has been told the camera is on (it may still be opening).
    camera_told: std::sync::atomic::AtomicBool,
    /// Counts the times the camera was switched on or off.
    camera_turn: AtomicU32,
    /// Why the camera couldn't be opened, until the window says so and lets the button out.
    pub camera_failed: Mutex<Option<String>>,
    /// The stream the computer chose (its stream message), until the window has looked at it.
    pub stream_mode: Mutex<Option<Mode>>,
    /// The computer wants a code from an authenticator app (with the tries left after a wrong
    /// one), until the window has asked for it.
    pub second_factor: Mutex<Option<Option<u32>>>,
    /// What was copied on the computer, whole, until the window takes it: its type and bytes.
    pub copies: Mutex<Vec<(String, Vec<u8>)>>,
    /// What became of files sent to the computer, until the window says so: whether it
    /// arrived, and where it was put or why not.
    pub results: Mutex<Vec<(bool, String)>>,
    /// What the computer offers now: what it said at the start, then whatever it has said since
    /// (its owner can switch the clipboard and files on and off while a device is connected).
    pub features: Mutex<Vec<String>>,
    /// The computer changed what it offers, until the window has caught up.
    pub features_changed: std::sync::atomic::AtomicBool,
    /// The computer said the second display is gone, and why, until the window has closed it.
    pub second_gone: Mutex<Option<String>>,
    /// Where files from the computer go.
    pub folder: Mutex<PathBuf>,
    /// What became of files the computer sent, until the window answers it and says so: the
    /// computer's number for the file, and where it was put or why not.
    pub received: Mutex<Vec<remoteman_core::receive::Outcome>>,
    /// Counts the copies and the files sent.
    copy_seq: AtomicU32,
    file_seq: AtomicU32,
    /// Where controller rumble from the computer goes, once the viewer's `Pads` is running.
    pub rumble_sink: Mutex<Option<Arc<dyn Fn(u8, u8, u8) + Send + Sync>>>,
}

enum Msg {
    Stream(StreamInfo),
    /// The frame, its age when it arrived (if known), and when it arrived on GLib's
    /// monotonic clock.
    Frame(Vec<u8>, Option<i64>, i64),
}

struct Feed {
    tx: mpsc::SyncSender<Msg>,
    /// To the second display's decoder.
    tx2: mpsc::SyncSender<Msg>,
    shared: Arc<Shared>,
    /// Copies from the computer that are still arriving: (seq, mime, bytes).
    arriving: HashMap<u32, (u32, String, Vec<u8>)>,
    last_copy_seq: u32,
    /// Files from the computer that are still arriving.
    files: remoteman_core::receive::Receiver,
    pairing: Arc<Mutex<Option<(String, u32)>>>,
}

impl Handler for Feed {
    fn stream(&mut self, info: &StreamInfo) {
        *self.shared.format.lock().unwrap() = Some((info.width, info.height, info.refresh));
        crate::input::remote_width(info.width);
        // The pictures that follow are in this light.
        // (REMOTEMAN_TEST_PQ: an SDR stream taken as PQ, to try the HDR path without an HDR host.)
        let hdr = info.colour == "bt2020-pq" || std::env::var_os("REMOTEMAN_TEST_PQ").is_some();
        if hdr {
            eprintln!("remoteman: an HDR stream, SDR white at {} nits, brightest {}", info.sdr_white, info.peak);
        }
        *crate::present::LIGHT.lock().unwrap() = hdr.then(|| crate::present::Light { white: if info.sdr_white > 0 { info.sdr_white } else { 203 }, peak: if info.peak > 0 { info.peak } else { 1000 } });
        let _ = self.tx.send(Msg::Stream(info.clone()));
    }

    fn frame(&mut self, frame: &Frame, age_us: Option<i64>) {
        // Every frame leans on the one before, so none may be skipped here: if the decoder
        // falls behind, this waits, and the loss shows up upstream as a keyframe request.
        self.shared.bytes.fetch_add(frame.data.len() as u64, Ordering::Relaxed);
        self.shared.handed.fetch_add(1, Ordering::Relaxed);
        let now = std::time::Instant::now();
        if let Some(before) = self.shared.last_frame.lock().unwrap().replace(now) {
            self.shared.frame_gap_max.fetch_max((now - before).as_micros().min(u32::MAX as u128) as u32, Ordering::Relaxed);
        }
        let _ = self.tx.send(Msg::Frame(frame.data.clone(), age_us, crate::monotonic_us()));
    }

    fn stream2(&mut self, info: &StreamInfo) {
        let _ = self.tx2.send(Msg::Stream(info.clone()));
    }

    fn frame2(&mut self, frame: &Frame, age_us: Option<i64>) {
        let _ = self.tx2.send(Msg::Frame(frame.data.clone(), age_us, crate::monotonic_us()));
    }

    fn pairing(&mut self, code: &str, seconds: u32) {
        *self.pairing.lock().unwrap() = Some((code.to_owned(), seconds));
    }

    fn cursor_shape(&mut self, shape: &CursorShape) {
        *self.shared.cursor.lock().unwrap() = Some(shape.clone());
        crate::input::remote_shape(shape);
    }

    fn cursor_at(&mut self, x: f32, y: f32, visible: bool) {
        *self.shared.cursor_at.lock().unwrap() = Some((x, y, visible));
        crate::input::remote_visible(visible);
    }

    fn blob(&mut self, event: &BlobEvent) {
        let folder = self.shared.folder.lock().unwrap().clone();
        if let Some(outcome) = self.files.blob(event, &folder) {
            self.shared.received.lock().unwrap().push(outcome);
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
                    }
                }
            }
        }
    }

    fn message(&mut self, message: &Message) {
        match message {
            Message::FileResult { ok, message, .. } => self.shared.results.lock().unwrap().push((*ok, message.clone())),
            // The computer lost a frame of the camera: the next one is whole.
            Message::CameraKeyframe => {
                if let Some(camera) = self.shared.camera.lock().unwrap().as_ref() {
                    camera.keyframe();
                }
            }
            // The computer took the second display away (or couldn't make it).
            Message::Display { index: 1, on: false, message, .. } => *self.shared.second_gone.lock().unwrap() = Some(message.clone()),
            Message::Status { host_us: Some(us), .. } => self.shared.host_us.store(*us, Ordering::Relaxed),
            Message::Features { features } => {
                *self.shared.features.lock().unwrap() = features.clone();
                self.shared.features_changed.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    fn supports_sound_red(&self) -> bool {
        true
    }

    fn sound_with_flags(&mut self, packet: &Packet, flags: u8) {
        // The player keeps an adaptive jitter buffer, recovers single-packet loss bit-exact
        // via RFC-2198 RED, and conceals any remaining gaps.
        if let Some(player) = self.shared.sound.lock().unwrap().as_ref() {
            let arrival_us = crate::monotonic_us().max(0) as u64;
            let is_red = flags & FLAG_RED != 0;
            player.push_packet(packet.seq, packet.start, &packet.data, is_red, arrival_us);
        }
    }

    fn sound(&mut self, packet: &Packet) {
        self.sound_with_flags(packet, if packet.start { FLAG_START } else { 0 });
    }

    fn rumble(&mut self, pad: u8, large: u8, small: u8) {
        if let Some(sink) = self.shared.rumble_sink.lock().unwrap().as_ref().cloned() {
            sink(pad, large, small);
        }
    }

    fn closed(&mut self, reason: &str) {
        *self.shared.closed.lock().unwrap() = Some(reason.to_owned());
    }
}

/// Start a thread that decodes one picture stream into `shared` (its newest picture, its
/// figures, and why it stopped if it did).
/// The thread that decodes a stream's frames. `main`: the session's own picture, shown on the
/// window's picture surface the moment it is decoded; the second display's is kept for its window.
fn decoding(shared: Arc<Shared>, main: bool) -> Result<mpsc::SyncSender<Msg>> {
    let (tx, rx) = mpsc::sync_channel::<Msg>(8);
    let s = shared;
    std::thread::Builder::new().name("decode".into()).spawn(move || {
        let mut decoder: Option<Decoder> = None;
        // Frames given to the decoder since its last picture, and when the first of them was;
        // how many pictures in a row it gave before that, one for each frame; and when a
        // keyframe was last asked for on its account.
        let mut barren: (u32, Option<std::time::Instant>) = (0, None);
        let mut in_step = 0u32;
        let mut asked: Option<std::time::Instant> = None;
        let mut had_picture = false;
        let mut errors_in_a_row = 0u32;
        while let Ok(msg) = rx.recv() {
            match msg {
                Msg::Stream(info) => match Decoder::new(info.mode.codec) {
                    Ok(d) => {
                        *s.stream_mode.lock().unwrap() = Some(info.mode);
                        *s.decoder.lock().unwrap() = format!("{} {}×{}", d.name, info.width, info.height);
                        decoder = Some(d);
                        had_picture = false;
                        errors_in_a_row = 0;
                    }
                    Err(e) => {
                        *s.closed.lock().unwrap() = Some(format!("{e:#}"));
                        return;
                    }
                },
                Msg::Frame(data, age, arrived) => {
                    let Some(d) = decoder.as_mut() else { continue };
                    if s.no_dmabuf.load(Ordering::Relaxed) {
                        d.stop_exporting();
                    }
                    let t = std::time::Instant::now();
                    s.fed.fetch_add(1, Ordering::Relaxed);
                    match d.decode(&data) {
                        Ok(Some(picture)) => {
                            had_picture = true;
                            errors_in_a_row = 0;
                            barren = (0, None);
                            in_step = in_step.saturating_add(1);
                            s.pictures.fetch_add(1, Ordering::Relaxed);
                            let took = t.elapsed().as_micros() as u32;
                            s.decode_us_max.fetch_max(took, Ordering::Relaxed);
                            s.decoded.fetch_add(1, Ordering::Relaxed);
                            if let Some(a) = age {
                                s.age_us.store((a.max(0) as u64) + took as u64, Ordering::Relaxed);
                                if main {
                                    s.arrival_age_us.store(a.max(0) as u64, Ordering::Relaxed);
                                    let mut ages = s.arrival_ages.lock().unwrap();
                                    if ages.len() < 1024 {
                                        ages.push(a.clamp(0, u32::MAX as i64) as u32);
                                    }
                                }
                            }
                            *s.picture_at.lock().unwrap() = Some(std::time::Instant::now());
                            *s.picture_arrived.lock().unwrap() = Some(arrived);
                            // Shown at once on the window's picture surface; kept for the window if
                            // there is none (X11).
                            let kept = if main { crate::present::offer(picture, arrived, &s.no_dmabuf) } else { Some(picture) };
                            if let Some(picture) = kept
                                && s.picture.lock().unwrap().replace(picture).is_some()
                            {
                                s.replaced.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        // No picture for this frame. One or two at a start is the decoder
                        // warming up; frame after frame for half a second is a decoder that
                        // has lost its footing, and only a keyframe gets it back. Nothing
                        // was lost on the way, so nothing else will ask for one.
                        Ok(None) => {
                            barren = (barren.0 + 1, barren.1.or(Some(t)));
                            // A decoder that has been giving a picture for every frame and
                            // now gives none for two has refused a frame (seen with a Mac's
                            // stream every 2048 frames: one frame names pictures the decoder
                            // was told to drop, and FFmpeg refuses it and all that follow).
                            // Ask at once; one that never was in step gets half a second.
                            let refused = in_step >= 10 && barren.0 >= 2;
                            let silent = barren.0 >= 3 && barren.1.is_some_and(|since| since.elapsed() > std::time::Duration::from_millis(500));
                            if (refused || silent) && asked.is_none_or(|a| a.elapsed() > std::time::Duration::from_millis(250)) {
                                s.stuck.store(true, Ordering::Relaxed);
                                asked = Some(std::time::Instant::now());
                                barren = (0, None);
                                in_step = 0;
                            }
                        }
                        Err(e) => {
                            if had_picture && errors_in_a_row < 5 {
                                errors_in_a_row += 1;
                                eprintln!("remoteman: decode error (recovering with keyframe): {e:#}");
                                d.flush();
                                if asked.is_none_or(|a| a.elapsed() > std::time::Duration::from_millis(250)) {
                                    s.stuck.store(true, Ordering::Relaxed);
                                    asked = Some(std::time::Instant::now());
                                }
                                barren = (0, None);
                                in_step = 0;
                            } else {
                                *s.closed.lock().unwrap() = Some(format!("{e:#}"));
                                return;
                            }
                        }
                    }
                }
            }
        }
    })?;
    Ok(tx)
}

pub struct Session {
    /// Shared with the input thread (weakly): the session ends when this goes.
    pub client: Arc<Client>,
    pub shared: Arc<Shared>,
    /// The second display's side: its newest picture and figures.
    pub second: Arc<Shared>,
}

pub struct Request {
    pub host: String,
    pub state: PathBuf,
    pub pair: bool,
    pub display: Display,
    pub decoders: Vec<Mode>,
    /// The computer's cursor comes apart from the picture, for this window's pointer to wear;
    /// otherwise the computer draws it into the picture.
    pub cursor: bool,
    /// The computer's user's password, if it said it is locked and this is the try after.
    pub unlock: Option<String>,
    /// Only into a session already running on the computer: never its login screen.
    pub attach_only: bool,
    pub wan_relay: Option<remoteman_core::WanRelay>,
    pub expect_fingerprint: Option<String>,
    /// Where files from the computer go.
    pub folder: PathBuf,
    /// Told the code to show, and the seconds there are, if the computer holds this device
    /// until its owner has confirmed it.
    pub pairing: Arc<Mutex<Option<(String, u32)>>>,
}

impl Session {
    /// Whether the computer offers a feature (`sound`, `clipboard`, `files`, ...).
    pub fn offers(&self, feature: &str) -> bool {
        self.shared.features.lock().unwrap().iter().any(|f| f == feature)
    }

    /// Play the computer's sound on this device's default output, or stop. While it plays
    /// here the computer's own speakers are silent, if the computer is set up that way.
    /// Share the clipboard with the computer from now on, or stop. Copies then go both ways.
    pub fn share_clipboard(&self, on: bool) {
        self.client.send_message(Message::Clipboard { on });
    }

    /// Send what was copied here: `text/plain;charset=utf-8` or `image/png`.
    pub fn send_copy(&self, kind: &str, bytes: Vec<u8>) {
        if bytes.is_empty() || bytes.len() as u64 > CLIPBOARD_LIMIT {
            return;
        }
        let header = ClipboardHeader { seq: self.shared.copy_seq.fetch_add(1, Ordering::Relaxed) + 1, mime: kind.to_owned(), size: bytes.len() as u64 };
        let blob = self.client.open_blob(BLOB_CLIPBOARD, serde_json::to_string(&header).unwrap_or_default());
        // Writing waits while the network is behind, which the window mustn't.
        let _ = std::thread::Builder::new().name("copy".into()).spawn(move || blob.write(&bytes) && blob.finish());
    }

    /// Send a file to the computer, which decides where it goes and answers when it is there
    /// (`Shared::results`). Fails at once if the file can't be opened.
    pub fn send_file(&self, path: &Path) -> Result<String> {
        let mut file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let header = FileHeader { id: self.shared.file_seq.fetch_add(1, Ordering::Relaxed) + 1, name: name.clone(), size };
        let blob = self.client.open_blob(BLOB_FILE, serde_json::to_string(&header).unwrap_or_default());
        let results = self.shared.clone();
        let said = name.clone();
        std::thread::Builder::new().name("file".into()).spawn(move || {
            let mut piece = vec![0u8; 256 * 1024];
            loop {
                match file.read(&mut piece) {
                    Ok(0) => {
                        blob.finish();
                        return;
                    }
                    Ok(n) if blob.write(&piece[..n]) => {}
                    // The connection went, or the file can't be read on: given up (dropping
                    // the blob tells the computer).
                    Ok(_) => return,
                    Err(e) => {
                        results.results.lock().unwrap().push((false, format!("{said} could not be read: {e}")));
                        return;
                    }
                }
            }
        })?;
        Ok(name)
    }

    /// Let the computer use this device's camera, or stop. `from`: a PipeWire camera node to
    /// read and no other, instead of the default camera. The camera is opened on a thread of
    /// its own, since one that doesn't answer takes seconds to give up on: if it can't be
    /// opened, the window hears why through `Shared::camera_failed`.
    pub fn set_camera(&self, on: bool, from: Option<&str>) {
        let off = Message::Camera { on: false, codec: String::new(), width: 0, height: 0, fps: 0 };
        // Each change of mind has a number, so a camera that opens after it was switched off
        // again is let go of.
        let turn = self.shared.camera_turn.fetch_add(1, Ordering::Relaxed) + 1;
        if !on {
            // (Never held while a camera stops: the computer's requests for a keyframe take
            // the lock too, on the connection's own thread.)
            let had = self.shared.camera.lock().unwrap().take();
            drop(had);
            if self.shared.camera_told.swap(false, Ordering::Relaxed) {
                self.client.send_message(off);
                println!("camera: {} frames sent", self.shared.camera_frames.swap(0, Ordering::Relaxed));
            }
            return;
        }
        if self.shared.camera_told.swap(true, Ordering::Relaxed) {
            return;
        }
        // Said first: frames that reach the computer before it are thrown away there.
        self.client.send_message(Message::Camera { on: true, codec: "h264".into(), width: 1280, height: 720, fps: 30 });
        let began = std::time::Instant::now();
        let (sender, shared, from) = (self.client.camera_sender(), self.shared.clone(), from.map(str::to_owned));
        let started = std::thread::Builder::new().name("camera-start".into()).spawn(move || {
            let counted = shared.clone();
            let opened = remoteman_camera::Source::start(from.as_deref(), move |data, key| {
                counted.camera_frames.fetch_add(1, Ordering::Relaxed);
                sender.send(data, key, began.elapsed().as_micros() as u64);
            });
            let current = || shared.camera_turn.load(Ordering::Relaxed) == turn;
            match opened {
                Ok(source) => {
                    let mut camera = shared.camera.lock().unwrap();
                    if current() {
                        *camera = Some(source);
                    }
                    // (Otherwise it was switched off meanwhile, and the camera is let go of here.)
                }
                Err(e) if current() => *shared.camera_failed.lock().unwrap() = Some(format!("{e:#}")),
                Err(_) => {}
            }
        });
        if let Err(e) = started {
            *self.shared.camera_failed.lock().unwrap() = Some(e.to_string());
        }
    }

    /// Let the computer use this device's microphone, or stop. `from`: a PipeWire node to
    /// record and no other, instead of the default microphone.
    pub fn set_microphone(&self, on: bool, from: Option<&str>) -> Result<()> {
        let mut microphone = self.shared.microphone.lock().unwrap();
        if !on {
            if microphone.take().is_some() {
                self.client.send_message(Message::Mic { on: false, codec: String::new(), rate: 0, channels: 0, frame_us: 0 });
            }
            return Ok(());
        }
        if microphone.is_some() {
            return Ok(());
        }
        let began = std::time::Instant::now();
        let sender = self.client.mic_sender();
        // Silence is left out by the recorder; the first packet after a gap says so.
        let mut last = None::<u64>;
        let capture = remoteman_audio::MicCapture::open("remoteman", from, move || began.elapsed().as_micros() as u64, move |packet| {
            let start = last.is_none_or(|at| packet.capture_us.saturating_sub(at) > 25_000);
            last = Some(packet.capture_us);
            sender.send(start, packet.seq, packet.capture_us, &packet.data);
        })?;
        self.client.send_message(Message::Mic { on: true, codec: "opus".into(), rate: remoteman_audio::SAMPLE_RATE, channels: 1, frame_us: remoteman_audio::FRAME_US as u32 });
        *microphone = Some(capture);
        Ok(())
    }

    /// `to`: a PipeWire node to play on and no other, instead of the default output.
    pub fn set_sound(&self, on: bool, to: Option<&str>) -> Result<()> {
        let mut player = self.shared.sound.lock().unwrap();
        if on && player.is_none() {
            *player = Some(remoteman_audio::Player::open("remoteman", to)?);
        } else if !on {
            if let Some(p) = player.take() {
                let s = p.stats();
                println!("sound: {} packets played, {} RED recovered, {} concealed, {} late, {} skipped", s.played, s.red_recovered, s.concealed, s.late, s.skipped);
            }
        }
        self.client.send_message(Message::Sound { on, channels: 0 });
        Ok(())
    }

    /// Connect (this blocks) and start decoding.
    pub fn start(r: Request) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        *shared.folder.lock().unwrap() = r.folder.clone();
        let tx = decoding(shared.clone(), true)?;
        // The second display's picture, when there is one, is decoded apart and kept apart.
        let second = Arc::new(Shared::default());
        let tx2 = decoding(second.clone(), false)?;
        let hostname = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_owned()).unwrap_or_else(|_| "Linux".into());
        let options = Options { host: r.host, state: r.state, name: hostname, pair: r.pair, display: r.display, decoders: r.decoders, input_mode: Default::default(), test_drop_one_in: None, test_delay_lost_ms: None, unlock: r.unlock.clone(), attach_only: r.attach_only, cursor: r.cursor, wan_relay: r.wan_relay, expect_fingerprint: r.expect_fingerprint };
        let client = Client::connect(options, Feed { tx, tx2, shared: shared.clone(), arriving: HashMap::new(), last_copy_seq: 0, files: Default::default(), pairing: r.pairing.clone() })?;
        // What it said in its hello, unless it has already said otherwise since.
        if !shared.features_changed.load(Ordering::Relaxed) {
            *shared.features.lock().unwrap() = client.host_features.clone();
        }
        Ok(Self { client: Arc::new(client), shared, second })
    }
}
