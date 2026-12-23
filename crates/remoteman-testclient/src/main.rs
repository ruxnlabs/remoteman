//! `remoteman-testclient HOST:PORT [options]`: a client with no screen.
//!
//!     --state DIR        where this client's identity and known hosts live
//!     --pair             accept whichever host answers, and remember it
//!     --size WxH         the display to ask for (default 2752x2064)
//!     --scale S          its scale (default 2)
//!     --refresh HZ       its refresh rate (default 120)
//!     --decoders LIST    in order of preference, from av1, hevc444, hevc (default av1,hevc444,hevc)
//!     --seconds N        how long to run (default 10)
//!     --out FILE         save the video stream, bare (playable by FFmpeg)
//!     --record FILE      save what the app would be handed, frame by frame (format below)
//!     --input-demo       move the pointer, click, type and touch while running
//!     --pointer-demo     move the pointer in a circle and nothing else (safe on a desktop in use)
//!     --script FILE      send input from a script while running, one step a line:
//!                          wait SECONDS | move X Y | click X Y | key enter|tab|esc|space|HEX
//!                          moveby DX DY | scroll DX DY (both in display pixels)
//!                          text WORDS | textfile PATH | mark NAME
//!                          sound on|off | mic PACKETS | camera FRAMES | clip WORDS
//!                          clippng PATH | file PATH | bitrate BITS | resize WxH | keyframe
//!                          adapt on|off | gaming on|off
//!                        X and Y are fractions of the display. `textfile` types a file's
//!                        contents without showing them. `mark` prints how many frames have
//!                        arrived, to find that moment in a stream saved with --out.
//!                        The last row is the features: ask for the desktop's sound; send
//!                        made-up microphone packets (100 a second) or camera frames (30 a
//!                        second); copy WORDS to the host's clipboard; send a file; cap the
//!                        bitrate; change the display's size. What comes back is printed;
//!                        with RM_TESTCLIENT_SAVE=DIR, pictures copied on the host and files
//!                        it sends are saved there too (files are answered with file_result).
//!     --adapt on|off     say at once whether the host may send a picture smaller than the display
//!     --gaming [on|off]  hint interactive gaming mode to the host right after connecting (default on)
//!     --cursor           draw the cursor ourselves: ask for its shape and position apart
//!     --pointer-picture N  on a still screen, with the pointer drawn into the picture by the
//!                        host (no --cursor): move the pointer N times and time each move
//!                        until the next frame arrives: a hand's way into the picture
//!                        (the host's desktop, capture, encoder and the network)
//!     --pointer-delay N  with --cursor's channel: move the pointer N times between two places
//!                        and time each move until the host reports the pointer there (the
//!                        way of a move without the picture: to the host, into its desktop,
//!                        and back as a cursor position)
//!     --drop-one-in N    throw away one video packet in N, as a lossy network would
//!     --delay-lost MS    hold each loss report back this long, as a slow path to the host would
//!     --placement P      extend (default), main or only: where the display sits on the host
//!     --hdr HEADROOM     the display shows HDR, this many times brighter than its SDR white

//!
//! A recording (`--record`) is for testing decoders without a host. It is:
//!   the line `RMREC1`, then one line of JSON, the stream description:
//!     {"codec":"av1"|"hevc","chroma":"420"|"444","depth":10,"width":W,"height":H,"refresh":HZ,"colour":"bt709"}
//!   then, for every frame in order, little-endian:
//!     u32 length of the data, u8 keyframe (1 or 0), u32 frame number, u64 capture time in
//!     microseconds on the host's clock, and the data (HEVC Annex-B, or AV1 OBUs).
//! The first frame is always a keyframe.

mod h264;

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use remoteman_core::media::{BLOB_CLIPBOARD, BLOB_FILE, ClipboardHeader, FileHeader};
use remoteman_core::{BlobEvent, Button, Chroma, Client, Codec, CursorShape, Display, Event, Frame, Handler, Message, Mode, Options, Packet, Placement, Side, StreamInfo, TouchPhase};

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() { 0.0 } else { sorted[((sorted.len() - 1) as f64 * p) as usize] }
}

#[derive(Default)]
struct Seen {
    arrivals: Vec<Instant>,
    ages: Vec<f64>,
    bytes: usize,
    keys: u32,
    recoveries: u32,
    /// Cursor shapes and positions reported, and the last of each.
    shapes: Vec<(u32, u32, i32, i32)>,
    positions: u32,
    motion_acks: u32,
    max_motion: u64,
    last_at: Option<(f32, f32, bool)>,
    /// For --pointer-delay: every position reported, and when.
    reported: Vec<(Instant, f32, f32)>,
    closed: Option<String>,
    /// Every frame handed over, the first two seconds' included (what --out has saved).
    saved: u32,
    /// The second display: its frames and how many of them were keyframes.
    second: (u32, u32),
    /// Sound packets, how many were missing in between, and the last one's number.
    sound: (u32, u32, Option<u32>),
    /// The sound decoded, left channel only, up to half a minute of it.
    heard: Vec<f32>,
    /// Blobs coming in: kind, header, content so far.
    blobs: std::collections::BTreeMap<u32, (u8, String, Vec<u8>)>,
    /// Answers to send the host (to files it sent).
    answers: Vec<Message>,
}

/// A simple sum of bytes, to tell a file arrived as it was sent.
fn sum_of(content: &[u8]) -> u32 {
    content.iter().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(*b as u32))
}

struct Watcher {
    /// For the desktop's sound (made at the first packet).
    decoder: Option<remoteman_audio::Decoder>,
    seen: Arc<Mutex<Seen>>,
    file: Option<std::fs::File>,
    record: Option<std::fs::File>,
    warm: Instant,
}

impl Handler for Watcher {
    fn stream2(&mut self, s: &StreamInfo) {
        println!("second display: {:?} {:?} {}-bit, {}x{} at {} Hz", s.mode.codec, s.mode.chroma, s.mode.depth, s.width, s.height, s.refresh);
    }

    fn frame2(&mut self, frame: &Frame, _age_us: Option<i64>) {
        let mut s = self.seen.lock().unwrap();
        s.second.0 += 1;
        s.second.1 += frame.key as u32;
    }

    fn stream(&mut self, s: &StreamInfo) {
        println!("stream: {:?} {:?} {}-bit, {}x{} at {} Hz, {} (sdr_white {}, peak {})", s.mode.codec, s.mode.chroma, s.mode.depth, s.width, s.height, s.refresh, s.colour, s.sdr_white, s.peak);
        if let Some(f) = self.record.as_mut() {
            let codec = if s.mode.codec == Codec::Av1 { "av1" } else { "hevc" };
            let chroma = if s.mode.chroma == Chroma::C444 { "444" } else { "420" };
            let _ = writeln!(
                f,
                "RMREC1\n{{\"codec\":\"{codec}\",\"chroma\":\"{chroma}\",\"depth\":{},\"width\":{},\"height\":{},\"refresh\":{},\"colour\":\"{}\"}}",
                s.mode.depth, s.width, s.height, s.refresh, s.colour
            );
        }
    }

    fn frame(&mut self, frame: &Frame, age_us: Option<i64>) {
        if let Some(f) = self.file.as_mut() {
            let _ = f.write_all(&frame.data);
        }
        if let Some(f) = self.record.as_mut() {
            let mut head = Vec::with_capacity(17);
            head.extend_from_slice(&(frame.data.len() as u32).to_le_bytes());
            head.push(frame.key as u8);
            head.extend_from_slice(&frame.number.to_le_bytes());
            head.extend_from_slice(&frame.capture_us.to_le_bytes());
            let _ = f.write_all(&head).and_then(|()| f.write_all(&frame.data));
        }
        let mut s = self.seen.lock().unwrap();
        s.saved += 1;
        if Instant::now() < self.warm {
            return;
        }
        s.arrivals.push(Instant::now());
        s.bytes += frame.data.len();
        s.keys += frame.key as u32;
        s.recoveries += frame.recovery as u32;
        if let Some(age) = age_us {
            s.ages.push(age as f64 / 1000.0);
        }
    }

    fn cursor_shape(&mut self, s: &CursorShape) {
        self.seen.lock().unwrap().shapes.push((s.width, s.height, s.hot_x, s.hot_y));
    }

    fn cursor_at_motion(&mut self, x: f32, y: f32, visible: bool, motion: Option<u64>) {
        let mut s = self.seen.lock().unwrap();
        s.positions += 1;
        if let Some(m) = motion {
            if m > s.max_motion {
                s.max_motion = m;
            }
            s.motion_acks += 1;
        }
        s.last_at = Some((x, y, visible));
        s.reported.push((Instant::now(), x, y));
    }

    fn message(&mut self, message: &Message) {
        println!("host says: {}", serde_json::to_string(message).unwrap_or_default());
    }

    fn pairing(&mut self, code: &str, seconds: u32) {
        println!("pairing: this device is new to the host; its owner has {seconds} s to confirm the code {code}");
    }

    fn sound(&mut self, packet: &Packet) {
        let mut s = self.seen.lock().unwrap();
        // A packet marked as a start begins a new count (after a pause, or from another agent).
        let missing = s.sound.2.filter(|_| !packet.start).map_or(0, |last| packet.seq.saturating_sub(last).saturating_sub(1));
        s.sound = (s.sound.0 + 1, s.sound.1 + missing, Some(packet.seq));
        if s.sound.0 == 1 {
            // What a player is first handed, to set beside another host's.
            println!("first sound packet: start {}, seq {}, time {} us, {} bytes, Opus TOC {:#04x}", packet.start, packet.seq, packet.time_us, packet.data.len(), packet.data.first().copied().unwrap_or(0));
        }
        // Decode it, to say at the end what was heard.
        if self.decoder.is_none() {
            self.decoder = remoteman_audio::Decoder::new(remoteman_audio::Channels::Stereo).ok();
        }
        let mut frame = [0f32; remoteman_audio::FRAME_SAMPLES * 2];
        if let Some(Ok(())) = self.decoder.as_mut().map(|d| d.decode(&packet.data, &mut frame)) {
            if s.heard.len() < 48_000 * 30 {
                s.heard.extend(frame.chunks(2).map(|lr| lr[0]));
            }
        }
    }

    fn blob(&mut self, event: &BlobEvent) {
        let mut s = self.seen.lock().unwrap();
        match event {
            BlobEvent::Open { id, kind, header } => {
                s.blobs.insert(*id, (*kind, header.clone(), Vec::new()));
            }
            BlobEvent::Data { id, bytes } => {
                if let Some(b) = s.blobs.get_mut(id) {
                    b.2.extend_from_slice(bytes);
                }
            }
            BlobEvent::Close { id, complete } => {
                let Some((kind, header, content)) = s.blobs.remove(id) else { return };
                let save = std::env::var_os("RM_TESTCLIENT_SAVE").map(PathBuf::from);
                if kind == BLOB_CLIPBOARD && *complete && header.contains("text/plain") {
                    println!("clipboard from the host {header}: {}", String::from_utf8_lossy(&content));
                } else if kind == BLOB_CLIPBOARD && *complete {
                    println!("clipboard from the host {header}: {} bytes, sum {:08x}", content.len(), sum_of(&content));
                    if let Some(dir) = save {
                        let _ = std::fs::write(dir.join(format!("clip-{id}.png")), &content);
                    }
                } else if kind == BLOB_FILE {
                    let h = serde_json::from_str::<FileHeader>(&header).ok();
                    println!("file from the host {header}: {} bytes, sum {:08x}, complete {complete}", content.len(), sum_of(&content));
                    if let (Some(dir), Some(h), true) = (save, h.as_ref(), *complete) {
                        let _ = std::fs::write(dir.join(remoteman_core::media::safe_file_name(&h.name)), &content);
                    }
                    if let Some(h) = h {
                        let ok = *complete && content.len() as u64 == h.size;
                        s.answers.push(Message::FileResult { id: h.id, ok, message: if ok { "taken by the test client".into() } else { "it didn't arrive whole".into() } });
                    }
                } else {
                    println!("blob of kind {kind:#x} {header}: {} bytes, complete {complete}", content.len());
                }
            }
        }
    }

    fn closed(&mut self, reason: &str) {
        self.seen.lock().unwrap().closed = Some(reason.to_owned());
    }
}

fn parse_on_off(raw: &str) -> Result<bool> {
    match raw {
        "on" => Ok(true),
        "off" => Ok(false),
        other => bail!("expected 'on' or 'off', got '{other}'"),
    }
}

fn parse_gaming_arg(args: &mut std::iter::Peekable<impl Iterator<Item = String>>) -> bool {
    match args.peek().map(String::as_str) {
        Some("on") => {
            args.next();
            true
        }
        Some("off") => {
            args.next();
            false
        }
        _ => true,
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let host = args.next().context("usage: remoteman-testclient HOST:PORT [options]")?;
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let (mut state, mut pair, mut size, mut scale, mut refresh, mut secs) = (home.join(".local/state/remoteman"), false, (2752u32, 2064u32), 2.0f32, 120u32, 10u64);
    let mut unlock = None::<String>;
    let mut attach_only = false;
    let (mut out, mut record, mut demo, mut cursor, mut decoders) = (None::<PathBuf>, None::<PathBuf>, false, false, "av1,hevc444,hevc".to_owned());
    let mut circle = false;
    let mut pointer_delay = None::<u32>;
    let mut pointer_picture = None::<u32>;
    let mut raw_mouse_bench = None::<u32>;
    let mut script = None::<PathBuf>;
    let mut adapt = None::<bool>;
    let mut gaming = None::<bool>;
    let mut drop_one_in = None::<u32>;
    let mut delay_lost = None::<u32>;
    let mut cursor_motion_ids = 0u32;
    let mut directwire = false;
    let mut placement = Placement::Extend;
    let mut headroom = 0.0f32;
    while let Some(a) = args.next() {
        let mut value = || args.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--state" => state = value()?.into(),
            "--pair" => pair = true,
            "--size" => {
                let v = value()?;
                let (w, h) = v.split_once('x').context("--size WxH")?;
                size = (w.parse()?, h.parse()?);
            }
            "--scale" => scale = value()?.parse()?,
            "--refresh" => refresh = value()?.parse()?,
            "--seconds" => secs = value()?.parse()?,
            "--decoders" => decoders = value()?,
            "--out" => out = Some(value()?.into()),
            "--record" => record = Some(value()?.into()),
            "--input-demo" => demo = true,
            "--pointer-demo" => circle = true,
            "--script" => script = Some(value()?.into()),
            "--adapt" => adapt = Some(value()? == "on"),
            "--gaming" => gaming = Some(parse_gaming_arg(&mut args)),
            "--gaming=on" => gaming = Some(true),
            "--gaming=off" => gaming = Some(false),
            "--cursor" => cursor = true,
            "--pointer-picture" => pointer_picture = Some(value()?.parse()?),
            "--pointer-delay" => {
                pointer_delay = Some(value()?.parse()?);
                cursor = true;
            }
            "--directwire" => {
                directwire = true;
                cursor = true;
            }
            "--raw-mouse-bench" => {
                raw_mouse_bench = Some(value()?.parse()?);
                cursor = true;
            }
            "--hdr" => headroom = value()?.parse().context("--hdr HEADROOM")?,
            // The host user's password, for a host that is locked (tests only: it shows in the process list).
            "--unlock" => unlock = Some(value()?),
            // Only into a session already running on the host: never its login screen.
            "--attach-only" => attach_only = true,
            "--drop-one-in" => drop_one_in = Some(value()?.parse()?),
            "--delay-lost" => delay_lost = Some(value()?.parse()?),
            "--placement" => {
                placement = match value()?.as_str() {
                    "extend" => Placement::Extend,
                    "main" => Placement::Main,
                    "only" => Placement::Only,
                    "mirror" => Placement::Mirror,
                    other => bail!("unknown placement {other}"),
                }
            }
            other => bail!("unknown option {other}"),
        }
    }
    let decoders: Vec<Mode> = decoders
        .split(',')
        .map(|d| {
            Ok(match d {
                "av1" => Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
                "hevc444" => Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
                "hevc" => Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
                other => bail!("unknown decoder {other}"),
            })
        })
        .collect::<Result<_>>()?;


    let file = match &out {
        Some(p) => Some(std::fs::File::create(p).with_context(|| format!("create {}", p.display()))?),
        None => None,
    };
    let seen = Arc::new(Mutex::new(Seen::default()));
    let record = match &record {
        Some(p) => Some(std::fs::File::create(p).with_context(|| format!("create {}", p.display()))?),
        None => None,
    };
    let watcher = Watcher { decoder: None, seen: seen.clone(), file, record, warm: Instant::now() + Duration::from_secs(2) };
    let input_mode = if directwire { remoteman_core::InputMode::Clicks } else { Default::default() };
    let options = Options { host, state, name: "testclient".into(), pair, display: Display { width: size.0, height: size.1, scale, refresh, placement, hdr: headroom > 0.0, headroom }, decoders, input_mode, test_drop_one_in: drop_one_in, test_delay_lost_ms: delay_lost, unlock: unlock.clone(), attach_only, cursor, wan_relay: None, expect_fingerprint: None };
    let client = Client::connect(options, watcher)?;
    println!("host: {} ({}), features {:?}, fingerprint {}", client.host_name, client.host_os, client.host_features, &client.host_fingerprint[..12]);

    if let Some(on) = adapt {
        client.send_message(Message::Configure { display: None, bitrate: None, decoders: None, adapt: Some(on), gaming: None });
    }
    if let Some(on) = gaming {
        client.send_message(Message::Configure { display: None, bitrate: None, decoders: None, adapt: None, gaming: Some(on) });
    }
    let end = Instant::now() + Duration::from_secs(secs);
    if let Some(path) = &script {
        let steps = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        for (i, line) in steps.lines().enumerate() {
            if seen.lock().unwrap().closed.is_some() {
                break;
            }
            let line = line.trim();
            let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
            let xy = || -> Result<(f32, f32)> {
                let (x, y) = rest.trim().split_once(' ').with_context(|| format!("line {}: X Y", i + 1))?;
                Ok((x.parse()?, y.trim().parse()?))
            };
            match word {
                "" | "#" => {}
                "wait" => {
                    let until = Instant::now() + Duration::from_secs_f32(rest.trim().parse().with_context(|| format!("line {}: wait SECONDS", i + 1))?);
                    while Instant::now() < until {
                        let answers = std::mem::take(&mut seen.lock().unwrap().answers);
                        for a in answers {
                            client.send_message(a);
                        }
                        std::thread::sleep(until.saturating_duration_since(Instant::now()).min(Duration::from_millis(100)));
                    }
                }
                "clippng" => {
                    let path = std::path::Path::new(rest.trim());
                    let content = std::fs::read(path).with_context(|| format!("line {}: read {}", i + 1, path.display()))?;
                    println!("copying a picture: {} bytes, sum {:08x}", content.len(), sum_of(&content));
                    client.send_message(Message::Clipboard { on: true });
                    let header = ClipboardHeader { seq: 1000 + i as u32, mime: "image/png".into(), size: content.len() as u64 };
                    let blob = client.open_blob(BLOB_CLIPBOARD, serde_json::to_string(&header)?);
                    blob.write(&content);
                    blob.finish();
                }
                "move" => {
                    let (x, y) = xy()?;
                    client.send(Event::PointerTo { x, y });
                }
                "click" => {
                    let (x, y) = xy()?;
                    client.send(Event::PointerTo { x, y });
                    std::thread::sleep(Duration::from_millis(80));
                    client.send(Event::Button { button: Button::Left, down: true });
                    std::thread::sleep(Duration::from_millis(60));
                    client.send(Event::Button { button: Button::Left, down: false });
                }
                "moveby" => {
                    let (dx, dy) = xy()?;
                    client.send(Event::PointerBy { dx, dy });
                }
                "scroll" => {
                    let (dx, dy) = xy()?;
                    client.send(Event::Scroll { dx, dy });
                }
                "key" => {
                    let usage = match rest.trim() {
                        "enter" => 0x28,
                        "esc" => 0x29,
                        "tab" => 0x2B,
                        "space" => 0x2C,
                        hex => u16::from_str_radix(hex.trim_start_matches("0x"), 16).with_context(|| format!("line {}: key NAME or HEX", i + 1))?,
                    };
                    client.send(Event::Key { usage, down: true });
                    std::thread::sleep(Duration::from_millis(40));
                    client.send(Event::Key { usage, down: false });
                }
                "text" => client.send(Event::Text(rest.to_owned())),
                "textfile" => {
                    let text = std::fs::read_to_string(rest.trim()).with_context(|| format!("line {}: read {}", i + 1, rest.trim()))?;
                    client.send(Event::Text(text.trim_end_matches('\n').to_owned()));
                }
                // A second display of this size beside the first (`display2 off` takes it away),
                // and which display the pointer steps that follow are on.
                "display2" => {
                    let message = match rest.trim() {
                        "off" => Message::Display { index: 1, on: false, display: None, side: Side::Right, message: String::new() },
                        asked => {
                            // `display2 WxH left`: on that side of everything else.
                            let (size, side) = asked.split_once(' ').unwrap_or((asked, "right"));
                            let side = match side.trim() {
                                "left" => Side::Left,
                                "above" => Side::Above,
                                "below" => Side::Below,
                                _ => Side::Right,
                            };
                            let (w, h) = size.split_once('x').with_context(|| format!("line {}: display2 WxH [left|above|below] or off", i + 1))?;
                            Message::Display { index: 1, on: true, display: Some(Display { width: w.parse()?, height: h.parse()?, scale: 1.0, refresh: 60, placement: Placement::Extend, hdr: false, headroom: 0.0 }), side, message: String::new() }
                        }
                    };
                    client.send_message(message);
                }
                "target" => client.send(Event::Display(rest.trim().parse().with_context(|| format!("line {}: target 0 or 1", i + 1))?)),
                "mark" => println!("mark {}: {} frames so far", rest.trim(), seen.lock().unwrap().saved),
                "sound" => client.send_message(Message::Sound { on: rest.trim() == "on", channels: 0 }),
                "mic" => {
                    let n: u32 = rest.trim().parse().with_context(|| format!("line {}: mic PACKETS", i + 1))?;
                    client.send_message(Message::Mic { on: true, codec: "opus".into(), rate: 48000, channels: 1, frame_us: 10_000 });
                    // A 1 kHz tone, as a microphone would send it.
                    let mut encoder = remoteman_audio::Encoder::new(remoteman_audio::Channels::Mono)?;
                    let start = Instant::now();
                    for seq in 0..n {
                        let frame: Vec<f32> = (0..remoteman_audio::FRAME_SAMPLES).map(|i| 0.25 * (std::f32::consts::TAU * 1000.0 * (seq as usize * remoteman_audio::FRAME_SAMPLES + i) as f32 / 48_000.0).sin()).collect();
                        client.send_mic(seq == 0, seq, start.elapsed().as_micros() as u64, &encoder.encode(&frame)?);
                        std::thread::sleep((start + Duration::from_millis((seq as u64 + 1) * 10)).saturating_duration_since(Instant::now()));
                    }
                    client.send_message(Message::Mic { on: false, codec: String::new(), rate: 0, channels: 0, frame_us: 0 });
                }
                "camera" => {
                    let n: u32 = rest.trim().parse().with_context(|| format!("line {}: camera FRAMES", i + 1))?;
                    client.send_message(Message::Camera { on: true, codec: "h264".into(), width: 1280, height: 720, fps: 30 });
                    let start = Instant::now();
                    for f in 0..n {
                        // About what a 2.5 Mbit/s camera sends: 10 kB a frame, a keyframe every 2 s.
                        client.send_camera(&vec![f as u8; 10_000], f % 60 == 0, start.elapsed().as_micros() as u64);
                        std::thread::sleep((start + Duration::from_millis((f as u64 + 1) * 33)).saturating_duration_since(Instant::now()));
                    }
                    client.send_message(Message::Camera { on: false, codec: String::new(), width: 0, height: 0, fps: 0 });
                }
                "camerafile" => {
                    // A real picture: an Annex-B H.264 file, sent a frame at a time, 30 a second.
                    let path = rest.trim();
                    let frames = h264::split_access_units(&std::fs::read(path).with_context(|| format!("line {}: camerafile {path}", i + 1))?);
                    client.send_message(Message::Camera { on: true, codec: "h264".into(), width: 1280, height: 720, fps: 30 });
                    let start = Instant::now();
                    for (f, frame) in frames.iter().enumerate() {
                        client.send_camera(&frame.data, frame.key, start.elapsed().as_micros() as u64);
                        std::thread::sleep((start + Duration::from_millis((f as u64 + 1) * 33)).saturating_duration_since(Instant::now()));
                    }
                    println!("camera: sent {} frames ({} keyframes) from {path}", frames.len(), frames.iter().filter(|f| f.key).count());
                    client.send_message(Message::Camera { on: false, codec: String::new(), width: 0, height: 0, fps: 0 });
                }
                "clip" => {
                    client.send_message(Message::Clipboard { on: true });
                    let header = ClipboardHeader { seq: 1, mime: "text/plain;charset=utf-8".into(), size: rest.len() as u64 };
                    let blob = client.open_blob(BLOB_CLIPBOARD, serde_json::to_string(&header)?);
                    blob.write(rest.as_bytes());
                    blob.finish();
                }
                "file" => {
                    let path = std::path::Path::new(rest.trim());
                    let content = std::fs::read(path).with_context(|| format!("line {}: read {}", i + 1, path.display()))?;
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let sum = sum_of(&content);
                    println!("sending {name}: {} bytes, sum {sum:08x}", content.len());
                    let blob = client.open_blob(BLOB_FILE, serde_json::to_string(&FileHeader { id: i as u32, name, size: content.len() as u64 })?);
                    for piece in content.chunks(64 * 1024) {
                        if !blob.write(piece) {
                            break;
                        }
                    }
                    blob.finish();
                }
                // Ask for a keyframe, as a client whose decoder refused a frame does.
                "keyframe" => {
                    println!("keyframe asked for at {} frames", seen.lock().unwrap().saved);
                    client.send_message(Message::Keyframe);
                }
                "adapt" => client.send_message(Message::Configure { display: None, bitrate: None, decoders: None, adapt: Some(rest.trim() == "on"), gaming: None }),
                "gaming" => {
                    let on = parse_on_off(rest.trim()).with_context(|| format!("line {}: gaming on|off", i + 1))?;
                    client.send_message(Message::Configure { display: None, bitrate: None, decoders: None, adapt: None, gaming: Some(on) });
                }
                "bitrate" => client.send_message(Message::Configure { display: None, bitrate: Some(rest.trim().parse().with_context(|| format!("line {}: bitrate BITS", i + 1))?), decoders: None, adapt: None, gaming: None }),
                "resize" => {
                    let (w, h) = rest.trim().split_once('x').with_context(|| format!("line {}: resize WxH", i + 1))?;
                    let display = Display { width: w.parse()?, height: h.parse()?, scale, refresh, placement, hdr: false, headroom: 0.0 };
                    client.send_message(Message::Configure { display: Some(display), bitrate: None, decoders: None, adapt: None, gaming: None });
                }
                other => bail!("line {}: unknown step {other}", i + 1),
            }
            // Moves follow each other like a hand's; everything else gets time to land.
            std::thread::sleep(Duration::from_millis(if word == "move" { 12 } else { 60 }));
        }
        println!("script done");
    }
    if let Some(moves) = pointer_picture {
        std::thread::sleep(Duration::from_secs(3));
        // The newest frame's arrival, and its age then (capture to received, in ms).
        let last = |seen: &Arc<Mutex<Seen>>| {
            let s = seen.lock().unwrap();
            s.arrivals.last().copied().map(|at| (at, s.ages.last().copied().unwrap_or(0.0)))
        };
        let mut delays: Vec<f64> = Vec::new();
        let mut before: Vec<f64> = Vec::new();
        let (mut unanswered, mut busy) = (0, 0);
        for i in 0..moves {
            // Only on a screen that is still: a frame in the last 30 ms means something else moves.
            if last(&seen).is_some_and(|(at, _)| at.elapsed() < Duration::from_millis(30)) {
                busy += 1;
                std::thread::sleep(Duration::from_millis(40));
                continue;
            }
            let (x, y) = (0.3 + (i % 2) as f32 * 0.4, 0.4 + (i % 3) as f32 * 0.1);
            let sent = Instant::now();
            if directwire {
                let id = client.pointer_to_tracked(x, y);
                if id > 0 {
                    cursor_motion_ids += 1;
                }
            } else {
                client.send(Event::PointerTo { x, y });
            }
            let mut found = None;
            while found.is_none() && sent.elapsed() < Duration::from_millis(250) {
                std::thread::sleep(Duration::from_micros(200));
                found = last(&seen).filter(|(at, _)| *at > sent);
            }
            match found {
                Some((at, age)) => {
                    let whole = (at - sent).as_secs_f64() * 1000.0;
                    delays.push(whole);
                    // What is left when the frame's own way (capture to here) is taken off: the
                    // move's way to the host and through its desktop until the frame is captured.
                    before.push(whole - age);
                }
                None => unanswered += 1,
            }
            // Until the picture is still again, and not in step with anybody's refresh.
            std::thread::sleep(Duration::from_millis(70 + (i as u64 * 7) % 19));
        }
        delays.sort_by(|a, b| a.partial_cmp(b).unwrap());
        before.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("pointer move to the next frame received ms: median {:.2}  p95 {:.2}  p99 {:.2}  max {:.2}  ({} moves, {unanswered} unanswered, {busy} skipped as the screen wasn't still)", pct(&delays, 0.5), pct(&delays, 0.95), pct(&delays, 0.99), delays.last().copied().unwrap_or(0.0), delays.len());
        println!("  of that, until the frame was captured ms: median {:.2}  p95 {:.2}  p99 {:.2}", pct(&before, 0.5), pct(&before, 0.95), pct(&before, 0.99));
    }
    if let Some(moves) = pointer_delay {
        std::thread::sleep(Duration::from_secs(3));
        let mut delays: Vec<f64> = Vec::new();
        let mut unanswered = 0;
        for i in 0..moves {
            // Two places far apart, each a little further along every time, so that a report
            // can only be this move's.
            let (x, y) = (0.25 + (i % 2) as f32 * 0.5 + (i / 2) as f32 * 0.0004, 0.4 + (i % 2) as f32 * 0.2);
            let sent = Instant::now();
            if directwire {
                let id = client.pointer_to_tracked(x, y);
                if id > 0 {
                    cursor_motion_ids += 1;
                }
            } else {
                client.send(Event::PointerTo { x, y });
            }
            let mut found = None;
            while found.is_none() && sent.elapsed() < Duration::from_millis(250) {
                std::thread::sleep(Duration::from_micros(200));
                found = seen.lock().unwrap().reported.iter().rev().take_while(|r| r.0 >= sent).find(|r| (r.1 - x).abs() < 0.0015 && (r.2 - y).abs() < 0.003).map(|r| r.0);
            }
            match found {
                Some(at) => delays.push((at - sent).as_secs_f64() * 1000.0),
                None => unanswered += 1,
            }
            // Not in step with anybody's refresh.
            std::thread::sleep(Duration::from_millis(23 + (i as u64 * 7) % 19));
        }
        delays.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("pointer move to its position reported back ms: median {:.2}  p95 {:.2}  p99 {:.2}  max {:.2}  ({} moves, {unanswered} unanswered)", pct(&delays, 0.5), pct(&delays, 0.95), pct(&delays, 0.99), delays.last().copied().unwrap_or(0.0), delays.len());
        if directwire {
            println!("directwire tracked absolute moves sent: {cursor_motion_ids}");
            let (click_id, motion_id) = client.button_at(0.01, 0.01, Button::Left, true);
            std::thread::sleep(Duration::from_millis(20));
            let _ = client.button_at(0.01, 0.01, Button::Left, false);
            println!("directwire atomic button_at down sent: click={click_id} motion={motion_id}");
            std::thread::sleep(Duration::from_millis(120));
            let s = seen.lock().unwrap();
            println!("directwire cursor motion acks: {} (max_motion={})", s.motion_acks, s.max_motion);
        }
    }
    if let Some(hz) = raw_mouse_bench {
        std::thread::sleep(Duration::from_secs(3));
        // Park cursor at the center of the display before relative moves.
        client.send(Event::PointerTo { x: 0.5, y: 0.5 });
        std::thread::sleep(Duration::from_millis(120));

        // 1. Discrete PointerBy round-trip latency (60 alternating +-40 px steps).
        let mut rel_delays: Vec<f64> = Vec::new();
        let mut unanswered = 0u32;
        for i in 0..60u32 {
            let before_x = seen.lock().unwrap().last_at.map(|p| p.0).unwrap_or(0.5);
            let dx = if i % 2 == 0 { 40.0 } else { -40.0 };
            let sent = Instant::now();
            client.send(Event::PointerBy { dx, dy: 0.0 });
            let mut found = None;
            while found.is_none() && sent.elapsed() < Duration::from_millis(250) {
                std::thread::sleep(Duration::from_micros(200));
                found = seen.lock().unwrap().reported.iter().rev().take_while(|r| r.0 >= sent).find(|r| {
                    let moved = r.1 - before_x;
                    if dx > 0.0 { moved > 0.005 } else { moved < -0.005 }
                }).map(|r| r.0);
            }
            match found {
                Some(at) => rel_delays.push((at - sent).as_secs_f64() * 1000.0),
                None => unanswered += 1,
            }
            std::thread::sleep(Duration::from_millis(23 + (i as u64 * 7) % 19));
        }
        rel_delays.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "raw mouse (PointerBy) to position reported back ms: median {:.2}  p95 {:.2}  p99 {:.2}  max {:.2}  ({} moves, {unanswered} unanswered)",
            pct(&rel_delays, 0.5),
            pct(&rel_delays, 0.95),
            pct(&rel_delays, 0.99),
            rel_delays.last().copied().unwrap_or(0.0),
            rel_delays.len()
        );

        // 2. Sustained high-rate PointerBy sweep at `hz` Hz for 10.5 seconds (oscillating +-2 px).
        client.send(Event::PointerTo { x: 0.5, y: 0.5 });
        std::thread::sleep(Duration::from_millis(50));
        let period = Duration::from_secs_f64(1.0 / hz.max(1) as f64);
        let sweep_start = Instant::now();
        let sweep_dur = Duration::from_millis(10_500);
        let mut sent_count = 0u64;
        let mut next_tick = sweep_start;
        while sweep_start.elapsed() < sweep_dur && seen.lock().unwrap().closed.is_none() {
            let phase = (sent_count / 20) % 4;
            let (dx, dy) = match phase {
                0 => (2.0, 0.0),
                1 => (0.0, 2.0),
                2 => (-2.0, 0.0),
                _ => (0.0, -2.0),
            };
            client.send(Event::PointerBy { dx, dy });
            sent_count += 1;
            next_tick += period;
            let now = Instant::now();
            if next_tick > now {
                let rem = next_tick - now;
                if rem > Duration::from_millis(2) {
                    std::thread::sleep(rem - Duration::from_millis(1));
                }
                while Instant::now() < next_tick {
                    std::hint::spin_loop();
                }
            }
        }
        let elapsed = sweep_start.elapsed().as_secs_f64();
        println!("raw mouse sustained sweep: sent {sent_count} PointerBy events in {elapsed:.2} s ({:.0} Hz)", sent_count as f64 / elapsed);
    }
    if circle {
        std::thread::sleep(Duration::from_secs(3));
        for i in 0..120 {
            let a = i as f32 / 120.0 * std::f32::consts::TAU;
            client.send(Event::PointerTo { x: 0.5 + 0.2 * a.cos(), y: 0.5 + 0.2 * a.sin() });
            std::thread::sleep(Duration::from_millis(16));
        }
        println!("pointer demo sent");
    }
    if demo {
        std::thread::sleep(Duration::from_secs(3));
        let mut script = vec![Event::PointerTo { x: 0.5, y: 0.5 }];
        script.extend((0..30).map(|i| Event::PointerTo { x: 0.5 + i as f32 * 0.005, y: 0.5 }));
        script.push(Event::Button { button: Button::Left, down: true });
        script.push(Event::Button { button: Button::Left, down: false });
        // h, i by key code (HID 0x0B, 0x0C), then text as typed.
        for usage in [0x0B, 0x0C] {
            script.push(Event::Key { usage, down: true });
            script.push(Event::Key { usage, down: false });
        }
        for usage in [0x0B, 0x0C] {
            script.push(Event::Key { usage, down: true });
            script.push(Event::Key { usage, down: false });
        }
        script.push(Event::Text("é".into()));
        script.push(Event::Text("x🙂".into()));
        script.push(Event::Scroll { dx: 0.0, dy: 30.0 });
        for i in 0..2 {
            let x = 0.25 + i as f32 * 0.1;
            script.push(Event::Touch { phase: TouchPhase::Down, slot: 0, x, y: 0.25 });
            script.push(Event::Touch { phase: TouchPhase::Move, slot: 0, x: x + 0.01, y: 0.26 });
            script.push(Event::Touch { phase: TouchPhase::Up, slot: 0, x: x + 0.01, y: 0.26 });
        }
        for e in script {
            client.send(e);
            std::thread::sleep(Duration::from_millis(60));
        }
        println!("input demo sent");
    }
    while Instant::now() < end && seen.lock().unwrap().closed.is_none() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let stats = client.stats();
    client.close();

    let mut s = seen.lock().unwrap();
    if let Some(reason) = s.closed.as_deref().filter(|r| !r.contains("done") && *r != "closed") {
        println!("the host ended the session: {reason}");
    }
    if s.sound.0 > 0 {
        println!("sound: {} packets, {} missing in between", s.sound.0, s.sound.1);
        // What was heard: its level, and its pitch by counting upward zero crossings where it
        // is loud enough to be a tone.
        let loud: Vec<f32> = s.heard.iter().copied().skip_while(|x| x.abs() < 0.02).collect();
        let peak = loud.iter().fold(0f32, |a, x| a.max(x.abs()));
        if peak > 0.02 {
            let end = loud.iter().rposition(|x| x.abs() > 0.02).unwrap_or(0);
            let tone = &loud[..end];
            let crossings = tone.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
            println!("heard: {:.2} s of sound, peak {peak:.2}, about {:.0} Hz", tone.len() as f32 / 48_000.0, crossings as f32 * 48_000.0 / tone.len().max(1) as f32);
        } else if !s.heard.is_empty() {
            println!("heard: only silence");
        }
    }
    if cursor {
        println!("cursor: {} shapes {:?}, {} positions, last {:?}", s.shapes.len(), s.shapes, s.positions, s.last_at);
    }
    let n = s.arrivals.len();
    println!("frames {n}, lost {}, keyframes {}, recovery points {}, loss reports {}", stats.lost, s.keys, s.recoveries, stats.keyframe_requests);
    // The first two seconds' frames included: what --out saved.
    println!("handed over {} frames in all", s.saved);
    if s.second.0 > 0 {
        println!("second display: {} frames, {} keyframes", s.second.0, s.second.1);
    }
    if n > 2 {
        let span = (s.arrivals[n - 1] - s.arrivals[0]).as_secs_f64();
        let mut iv: Vec<f64> = s.arrivals.windows(2).map(|p| (p[1] - p[0]).as_secs_f64() * 1000.0).collect();
        iv.sort_by(|a, b| a.partial_cmp(b).unwrap());
        s.ages.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("rate {:.1} fps, {:.1} Mbit/s", (n - 1) as f64 / span, s.bytes as f64 * 8.0 / span / 1e6);
        println!("interval ms: median {:.2}  p99 {:.2}  max {:.2}", pct(&iv, 0.5), pct(&iv, 0.99), iv[iv.len() - 1]);
        println!("capture to received ms: median {:.2}  p95 {:.2}  p99 {:.2}  (round trip {:.2} ms)", pct(&s.ages, 0.5), pct(&s.ages, 0.95), pct(&s.ages, 0.99), stats.round_trip_us as f64 / 1000.0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_gaming_arg, parse_on_off};

    #[test]
    fn parse_on_off_accepts_only_on_and_off() {
        assert!(parse_on_off("on").unwrap());
        assert!(!parse_on_off("off").unwrap());
        assert!(parse_on_off("").is_err());
        assert!(parse_on_off("true").is_err());
    }

    #[test]
    fn parse_gaming_arg_handles_bare_and_explicit_values() {
        let mut bare = std::iter::empty::<String>().peekable();
        assert!(parse_gaming_arg(&mut bare));

        let mut followed_by_flag = ["--seconds".to_owned(), "5".to_owned()].into_iter().peekable();
        assert!(parse_gaming_arg(&mut followed_by_flag));
        assert_eq!(followed_by_flag.next().as_deref(), Some("--seconds"));

        let mut explicit_on = ["on".to_owned(), "--seconds".to_owned()].into_iter().peekable();
        assert!(parse_gaming_arg(&mut explicit_on));
        assert_eq!(explicit_on.next().as_deref(), Some("--seconds"));

        let mut explicit_off = ["off".to_owned(), "--seconds".to_owned()].into_iter().peekable();
        assert!(!parse_gaming_arg(&mut explicit_off));
        assert_eq!(explicit_off.next().as_deref(), Some("--seconds"));
    }
}
