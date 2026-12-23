//! The core as a C interface, for Swift and anything else that isn't Rust: the client role
//! (`rm_client_*`) and the host role (`rm_host_*`). `include/remoteman_core.h` is the header;
//! keep the two in step by hand.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;

use crate::{BlobEvent, BlobSender, Button, Chroma, Client, Codec, CursorShape, Display, Event, Frame, FrameTiming, Handler, Message, Mode, Options, Packet, Placement, PenPhase, Side, StreamInfo, TouchPhase};

/// The app's callbacks. They are called from the core's threads, one at a time, with `ctx`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RmCallbacks {
    pub ctx: *mut c_void,
    /// codec: 0 HEVC, 1 AV1. chroma: 420 or 444. hdr: 0 BT.709, 1 BT.2020 PQ.
    pub on_stream: Option<extern "C" fn(ctx: *mut c_void, epoch: u16, codec: u8, chroma: u16, depth: u8, width: u32, height: u32, refresh: u32, hdr: u8)>,
    /// `data` is valid only during the call. `key`: bit 0 a keyframe, bit 1 a recovery point.
    /// `age_us` is -1 until the clocks have been compared.
    pub on_frame: Option<extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, key: u8, number: u32, capture_us: u64, age_us: i64)>,
    /// `reason` is valid only during the call. Nothing is called after this.
    pub on_closed: Option<extern "C" fn(ctx: *mut c_void, reason: *const c_char)>,
    /// The host's cursor image: `width * height * 4` bytes of premultiplied RGBA, rows top to
    /// bottom, valid only during the call. `width` 0: no cursor. Setting this callback is what
    /// asks the host to leave the cursor out of the picture.
    pub on_cursor_shape: Option<extern "C" fn(ctx: *mut c_void, rgba: *const u8, width: u32, height: u32, hot_x: i32, hot_y: i32)>,
    /// Where the host's cursor is, as fractions of the display; `visible` 0 when it has left it.
    pub on_cursor_at: Option<extern "C" fn(ctx: *mut c_void, x: f32, y: f32, visible: u8)>,
    /// One of the host's feature messages, as its JSON (docs/PROTOCOL.md, "Features"), valid
    /// only during the call.
    pub on_message: Option<extern "C" fn(ctx: *mut c_void, json: *const c_char)>,
    /// One packet of the desktop's sound (Opus), valid only during the call. `start` 1: the
    /// first after a pause.
    pub on_sound: Option<extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, start: u8, seq: u32, time_us: u64)>,
    /// A blob from the host. `what` 0: opened (`kind`, `header` as JSON); 1: a piece of its
    /// content (`data`, `len`); 2: closed (`complete` 1 if it is all there). `id` tells blobs
    /// apart. Pointers are valid only during the call.
    pub on_blob: Option<extern "C" fn(ctx: *mut c_void, what: u8, id: u32, kind: u8, header: *const c_char, data: *const u8, len: usize, complete: u8)>,
    /// How far connecting has got: 0 looking the host up, 1 reaching it and checking
    /// identities, 2 saying hello, 3 the host is making the display. Called on the thread
    /// inside `rm_client_connect`, before it returns; if it fails, the last stage given is the
    /// one that failed. After 3 come `on_stream` and the first `on_frame`.
    pub on_stage: Option<extern "C" fn(ctx: *mut c_void, stage: u8)>,
    /// This device is new to the host, whose owner now has `seconds` to confirm it there:
    /// show `code` (six digits, "123 456"), which the host shows too, for comparing. Called
    /// on the thread inside `rm_client_connect`, which goes on waiting: it returns with a
    /// session after a yes, and fails with "the host refused: not_paired: ..." after a no or
    /// when the time is up. `code` is valid only during the call.
    pub on_pairing: Option<extern "C" fn(ctx: *mut c_void, code: *const c_char, seconds: u32)>,
    /// The second display's picture starts (or starts afresh), after
    /// `rm_client_second_display`: as `on_stream`.
    pub on_stream2: Option<extern "C" fn(ctx: *mut c_void, epoch: u16, codec: u8, chroma: u16, depth: u8, width: u32, height: u32, refresh: u32, hdr: u8)>,
    /// One whole frame of the second display: as `on_frame`. (The last field: a caller built
    /// against an older header must not be given a struct that ends before it.)
    pub on_frame2: Option<extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, key: u8, number: u32, capture_us: u64, age_us: i64)>,
}

// SAFETY: the app promises its context may be used from another thread, one call at a time.
unsafe impl Send for RmCallbacks {}

thread_local! {
    static CURRENT_MOTION: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// During on_cursor_at only. Zero is the initial position, UINT64_MAX means unknown.
#[unsafe(no_mangle)]
pub extern "C" fn rm_current_cursor_motion() -> u64 {
    CURRENT_MOTION.get().unwrap_or(u64::MAX)
}

thread_local! {
    static CURRENT_FRAME: std::cell::Cell<(Option<FrameTiming>, u64)> = const { std::cell::Cell::new((None, 0)) };
    static CURRENT_SOUND_FLAGS: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// During `on_sound` only: raw sound header flags byte (bit 0 = `FLAG_START`, bit 1 = `FLAG_RED`).
/// Returns 0 outside `on_sound`.
#[unsafe(no_mangle)]
pub extern "C" fn rm_current_sound_flags() -> u8 {
    CURRENT_SOUND_FLAGS.get()
}

/// Sendable wrapper for the app's opaque callback pointer when sound/blob callbacks are
/// dispatched on dedicated core worker threads (joined cleanly before `on_closed`).
#[derive(Clone, Copy)]
struct CallbackCtx(*mut c_void);
// SAFETY: `RmCallbacks` already promises `ctx` may be accessed from core threads and stays alive
// until `on_closed` is invoked; `Client` joins all decoupled workers before calling `closed`.
unsafe impl Send for CallbackCtx {}

/// During `on_frame`, return 1 for matching host timestamps. The clock sample's round trip
/// is available independently. Missing values are zero.
///
/// # Safety
/// Each non-null output must point to a writable `u64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_current_frame_timing(
    encode_start_us: *mut u64, encode_end_us: *mut u64, send_us: *mut u64, sync_rtt_us: *mut u64,
) -> i32 {
    let (timing, rtt) = CURRENT_FRAME.get();
    unsafe {
        if !encode_start_us.is_null() { *encode_start_us = timing.map_or(0, |t| t.encode_start_us); }
        if !encode_end_us.is_null() { *encode_end_us = timing.map_or(0, |t| t.encode_end_us); }
        if !send_us.is_null() { *send_us = timing.map_or(0, |t| t.send_us); }
        if !sync_rtt_us.is_null() { *sync_rtt_us = rtt; }
    }
    timing.is_some() as i32
}

type OnBlob = extern "C" fn(ctx: *mut c_void, what: u8, id: u32, kind: u8, header: *const c_char, data: *const u8, len: usize, complete: u8);

fn give_blob(f: OnBlob, ctx: *mut c_void, event: &BlobEvent) {
    match event {
        BlobEvent::Open { id, kind, header } => {
            let header = CString::new(header.replace('\0', " ")).unwrap_or_default();
            f(ctx, 0, *id, *kind, header.as_ptr(), std::ptr::null(), 0, 0);
        }
        BlobEvent::Data { id, bytes } => f(ctx, 1, *id, 0, std::ptr::null(), bytes.as_ptr(), bytes.len(), 0),
        BlobEvent::Close { id, complete } => f(ctx, 2, *id, 0, std::ptr::null(), std::ptr::null(), 0, *complete as u8),
    }
}

/// The headroom the app last connected with (`hdr=` in its options), as bits; 0: SDR. A second
/// display asked for through `rm_client_second_display` is as the first in this.
static HEADROOM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn give_message(f: extern "C" fn(ctx: *mut c_void, json: *const c_char), ctx: *mut c_void, message: &Message) {
    if let Ok(json) = CString::new(serde_json::to_string(message).unwrap_or_default()) {
        f(ctx, json.as_ptr());
    }
}

impl RmCallbacks {
    /// Before an HDR stream starts: where SDR white sits in it and how bright it may go, in
    /// nits, through `on_message` as `{"t":"stream_light","index":0,"sdr_white":203,"peak":1000}`
    /// (`on_stream` keeps its arguments).
    fn light(&mut self, index: u8, s: &StreamInfo) {
        if let (Some(f), true) = (self.on_message, s.colour == "bt2020-pq")
            && let Ok(json) = CString::new(format!(r#"{{"t":"stream_light","index":{index},"sdr_white":{},"peak":{}}}"#, s.sdr_white, s.peak))
        {
            f(self.ctx, json.as_ptr());
        }
    }
}

impl Handler for RmCallbacks {
    fn stream(&mut self, s: &StreamInfo) {
        self.light(0, s);
        if let Some(f) = self.on_stream {
            let chroma = if s.mode.chroma == Chroma::C444 { 444 } else { 420 };
            f(self.ctx, s.epoch, (s.mode.codec == Codec::Av1) as u8, chroma, s.mode.depth, s.width, s.height, s.refresh, (s.colour == "bt2020-pq") as u8);
        }
    }

    fn frame(&mut self, frame: &Frame, age_us: Option<i64>) {
        self.frame_with_timing(frame, age_us, None, None);
    }

    fn frame_with_timing(&mut self, frame: &Frame, age_us: Option<i64>, timing: Option<&FrameTiming>, sync_rtt_us: Option<u64>) {
        if let Some(f) = self.on_frame {
            let previous = CURRENT_FRAME.replace((timing.copied(), sync_rtt_us.unwrap_or(0)));
            f(self.ctx, frame.data.as_ptr(), frame.data.len(), frame.key as u8 | (frame.recovery as u8) << 1, frame.number, frame.capture_us, age_us.unwrap_or(-1));
            CURRENT_FRAME.set(previous);
        }
    }

    fn stream2(&mut self, s: &StreamInfo) {
        self.light(1, s);
        if let Some(f) = self.on_stream2 {
            let chroma = if s.mode.chroma == Chroma::C444 { 444 } else { 420 };
            f(self.ctx, s.epoch, (s.mode.codec == Codec::Av1) as u8, chroma, s.mode.depth, s.width, s.height, s.refresh, (s.colour == "bt2020-pq") as u8);
        }
    }

    fn frame2(&mut self, frame: &Frame, age_us: Option<i64>) {
        if let Some(f) = self.on_frame2 {
            f(self.ctx, frame.data.as_ptr(), frame.data.len(), frame.key as u8 | (frame.recovery as u8) << 1, frame.number, frame.capture_us, age_us.unwrap_or(-1));
        }
    }

    fn cursor_shape(&mut self, s: &CursorShape) {
        if let Some(f) = self.on_cursor_shape {
            f(self.ctx, s.rgba.as_ptr(), s.width, s.height, s.hot_x, s.hot_y);
        }
    }

    fn cursor_at_motion(&mut self, x: f32, y: f32, visible: bool, motion: Option<u64>) {
        if let Some(f) = self.on_cursor_at {
            let previous = CURRENT_MOTION.replace(motion);
            f(self.ctx, x, y, visible as u8);
            CURRENT_MOTION.set(previous);
        }
    }

    fn message(&mut self, message: &Message) {
        if let Some(f) = self.on_message {
            give_message(f, self.ctx, message);
        }
    }

    fn sound(&mut self, p: &Packet) {
        self.sound_with_flags(p, if p.start { crate::media::FLAG_START } else { 0 });
    }

    fn supports_sound_red(&self) -> bool {
        cfg!(target_vendor = "apple")
    }

    fn sound_with_flags(&mut self, p: &Packet, flags: u8) {
        if let Some(f) = self.on_sound {
            let previous = CURRENT_SOUND_FLAGS.replace(flags);
            f(self.ctx, p.data.as_ptr(), p.data.len(), p.start as u8, p.seq, p.time_us);
            CURRENT_SOUND_FLAGS.set(previous);
        }
    }

    fn take_sound_sink(&mut self) -> Option<crate::SoundSink> {
        let f = self.on_sound?;
        let ctx = CallbackCtx(self.ctx);
        Some(Box::new(move |p, flags| {
            let ctx = &ctx;
            let previous = CURRENT_SOUND_FLAGS.replace(flags);
            f(ctx.0, p.data.as_ptr(), p.data.len(), p.start as u8, p.seq, p.time_us);
            CURRENT_SOUND_FLAGS.set(previous);
        }))
    }

    fn blob(&mut self, event: &BlobEvent) {
        if let Some(f) = self.on_blob {
            give_blob(f, self.ctx, event);
        }
    }

    fn take_blob_sink(&mut self) -> Option<crate::BlobSink> {
        let f = self.on_blob?;
        let ctx = CallbackCtx(self.ctx);
        Some(Box::new(move |event| {
            let ctx = &ctx;
            give_blob(f, ctx.0, event);
        }))
    }

    fn stage(&mut self, stage: crate::Stage) {
        if let Some(f) = self.on_stage {
            f(self.ctx, stage as u8);
        }
    }

    fn pairing(&mut self, code: &str, seconds: u32) {
        if let Some(f) = self.on_pairing {
            let code = CString::new(code).unwrap_or_default();
            f(self.ctx, code.as_ptr(), seconds);
        }
    }

    fn closed(&mut self, reason: &str) {
        if let Some(f) = self.on_closed {
            let reason = CString::new(reason.replace('\0', " ")).unwrap_or_default();
            f(self.ctx, reason.as_ptr());
        }
    }
}

/// Forget a host this device paired with: `host` as it was given to `rm_client_connect`. Its
/// key is thrown away, so connecting again needs pairing again. 1 forgotten, 0 it wasn't
/// known, -1 it couldn't be removed. The host still trusts this device until revoked there.
///
/// # Safety
/// Both must be valid C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_forget_host(state_dir: *const c_char, host: *const c_char) -> i32 {
    let (state, host) = unsafe { (text(state_dir), text(host)) };
    match crate::forget_host(std::path::Path::new(&state), &host) {
        Ok(known) => known as i32,
        Err(_) => -1,
    }
}

/// Whether this device has paired with `host`: 1 or 0.
///
/// # Safety
/// Both must be valid C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_knows_host(state_dir: *const c_char, host: *const c_char) -> i32 {
    let (state, host) = unsafe { (text(state_dir), text(host)) };
    crate::knows_host(std::path::Path::new(&state), &host) as i32
}

fn stored_pin(state: &str, host: &str) -> Option<String> {
    let value = std::fs::read_to_string(crate::known_host(std::path::Path::new(state), host)).ok()?;
    crate::parse_fingerprint(&value).ok()?;
    Some(value.trim().to_ascii_lowercase())
}

/// # Safety
/// Both strings must be valid; out must have room for len bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_pin(state_dir: *const c_char, host: *const c_char, out: *mut c_char, len: usize) -> i32 {
    if out.is_null() || len < 65 { return 0; }
    let Some(pin) = stored_pin(&unsafe { text(state_dir) }, &unsafe { text(host) }) else { return 0 };
    report(out, len, &pin);
    1
}

unsafe fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

fn report(err: *mut c_char, len: usize, message: &str) {
    if err.is_null() || len == 0 {
        return;
    }
    let bytes = message.as_bytes();
    let n = bytes.len().min(len - 1);
    // SAFETY: the caller gave a writable buffer of `len` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), err as *mut u8, n);
        *err.add(n) = 0;
    }
}

/// Connect to `host` ("name:port") and say hello. Blocks until the host answers or the attempt
/// fails. `decoders` is a comma-separated list in order of preference, from `av1`, `hevc444`,
/// `hevc`. With `pair` non-zero, a host not seen before is accepted and remembered. `options` is
/// a list of `key=value` pairs separated by `;` (null or empty for none); so far
/// `placement=extend|main|only`, where the display sits among the host's own. Returns null on
/// failure, with the reason in `err`.
///
/// # Safety
/// The strings must be valid C strings and `err` a writable buffer of `err_len` bytes (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_connect(
    host: *const c_char,
    state_dir: *const c_char,
    name: *const c_char,
    pair: i32,
    width: u32,
    height: u32,
    scale: f32,
    refresh: u32,
    decoders: *const c_char,
    options: *const c_char,
    callbacks: RmCallbacks,
    err: *mut c_char,
    err_len: usize,
) -> *mut Client {
    unsafe { rm_client_connect_with_attempt(host, state_dir, name, pair, width, height, scale, refresh, decoders, options, callbacks, err, err_len, std::ptr::null()) }
}

pub struct ConnectAttempt(tokio::sync::watch::Sender<bool>);

#[unsafe(no_mangle)]
pub extern "C" fn rm_connect_attempt_new() -> *mut ConnectAttempt {
    Box::into_raw(Box::new(ConnectAttempt(tokio::sync::watch::channel(false).0)))
}

/// # Safety
/// The caller owns a live attempt. Cancellation may race connection setup.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_connect_attempt_cancel(attempt: *const ConnectAttempt) {
    unsafe { &*attempt }.0.send_replace(true);
}

/// # Safety
/// Release once after the connect call and any cancellation have returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_connect_attempt_free(attempt: *mut ConnectAttempt) {
    drop(unsafe { Box::from_raw(attempt) });
}

fn parse_decoders(decoders: &str) -> Result<Vec<Mode>, String> {
    let mut modes = Vec::new();
    for d in decoders.split(',').map(str::trim).filter(|d| !d.is_empty()) {
        modes.push(match d {
            "av1" => Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
            "av1_8" => Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 },
            "hevc444" => Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
            "hevc" => Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
            "hevc_8" => Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 },
            other => return Err(format!("unknown decoder {other}")),
        });
    }
    Ok(modes)
}

/// # Safety
/// As rm_client_connect. A non-null attempt lives until this function returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_connect_with_attempt(
    host: *const c_char,
    state_dir: *const c_char,
    name: *const c_char,
    pair: i32,
    width: u32,
    height: u32,
    scale: f32,
    refresh: u32,
    decoders: *const c_char,
    options: *const c_char,
    callbacks: RmCallbacks,
    err: *mut c_char,
    err_len: usize,
    attempt: *const ConnectAttempt,
) -> *mut Client {
    let (host, state, name, decoders, options) = unsafe { (text(host), text(state_dir), text(name), text(decoders), text(options)) };
    let mut placement = Placement::Extend;
    let mut unlock = None;
    let mut unlock_pin = None;
    let mut attach_only = false;
    // `hdr=HEADROOM`: this screen can show HDR, that many times brighter than its SDR white.
    let mut headroom = 0.0f32;
    for pair in options.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some(("hdr", times)) = pair.split_once('=') {
            headroom = times.parse().unwrap_or(0.0);
            continue;
        }
        match pair.split_once('=') {
            Some(("placement", "extend")) => placement = Placement::Extend,
            Some(("placement", "main")) => placement = Placement::Main,
            Some(("placement", "only")) => placement = Placement::Only,
            Some(("placement", "mirror")) => placement = Placement::Mirror,
            Some(("way-in", "attach")) => attach_only = true,
            Some(("way-in", "any")) => attach_only = false,
            Some(("unlock-pin", pin)) => unlock_pin = Some(pin.to_ascii_lowercase()),
            // The host user's password, as hex of its UTF-8 bytes (it may hold any character).
            Some(("unlock-hex", hex)) => {
                let bytes: Option<Vec<u8>> = (0..hex.len() / 2).map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()).collect();
                match bytes.filter(|_| hex.len() % 2 == 0).and_then(|b| String::from_utf8(b).ok()) {
                    Some(password) => unlock = Some(password),
                    None => {
                        report(err, err_len, "unlock-hex is not hex of UTF-8 text");
                        return std::ptr::null_mut();
                    }
                }
            }
            _ => {
                report(err, err_len, &format!("unknown option {pair}"));
                return std::ptr::null_mut();
            }
        }
    }
    let modes = match parse_decoders(&decoders) {
        Ok(modes) => modes,
        Err(message) => {
            report(err, err_len, &message);
            return std::ptr::null_mut();
        }
    };
    HEADROOM.store(if headroom > 1.0 { headroom.to_bits() } else { 0 }, std::sync::atomic::Ordering::Relaxed);
    if let Some(pin) = &unlock_pin
        && stored_pin(&state, &host).as_ref() != Some(pin)
    {
        report(err, err_len, "The paired host changed before unlock.");
        return std::ptr::null_mut();
    }
    // Keep this exact certificate requirement through TLS, even if the pin file changes again.
    let given = crate::Given { expect: unlock_pin, ..Default::default() };
    let input_mode = if cfg!(target_os = "macos") && callbacks.on_cursor_shape.is_some() { crate::InputMode::Clicks } else { crate::InputMode::Legacy };
    let options = Options { host, state: PathBuf::from(state), name, pair: pair != 0, display: Display { width, height, scale, refresh, placement, hdr: headroom > 1.0, headroom: if headroom > 1.0 { headroom } else { 0.0 } }, decoders: modes, input_mode, test_drop_one_in: None, test_delay_lost_ms: None, cursor: callbacks.on_cursor_shape.is_some(), unlock, attach_only, wan_relay: None, expect_fingerprint: None };
    let result = if let Some(attempt) = unsafe { attempt.as_ref() } {
        let mut rx = attempt.0.subscribe();
        Client::connect_until(options, given, callbacks, async {
            let _ = rx.wait_for(|cancelled| *cancelled).await;
        })
    } else {
        Client::connect_given(options, given, callbacks)
    };
    match result {
        Ok(c) => Box::into_raw(Box::new(c)),
        Err(e) => {
            report(err, err_len, &format!("{e:#}"));
            std::ptr::null_mut()
        }
    }
}

/// The host's name, operating system and certificate fingerprint, as one line
/// "name\tos\tfingerprint", copied into `out`.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `out` must be writable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_host(client: *const Client, out: *mut c_char, len: usize) {
    let c = unsafe { &*client };
    report(out, len, &format!("{}\t{}\t{}", c.host_name, c.host_os, c.host_fingerprint));
}

/// What the host can do, from its hello, as a comma-separated list copied into `out`
/// ("video,input,cursor,placement,configure,sound"). An app offers only these.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `out` must be writable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_features(client: *const Client, out: *mut c_char, len: usize) {
    report(out, len, &unsafe { &*client }.host_features.join(","));
}

/// The code the host closed the connection with, for telling apart what `on_closed` means:
/// 0 the host stopped or another device took over, 1 something failed there, 2 the host's
/// owner ended this connection (reconnecting is fine), 3 this device was taken off the host's
/// trust list (it must pair again). -1 while the connection is up, and when it ended some
/// other way (the network, this side leaving). May be called from `on_closed`.
///
/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_close_code(client: *const Client) -> i32 {
    unsafe { &*client }.close_code().map_or(-1, |c| c as i32)
}

/// Frames lost, keyframes asked for, and the shortest round trip in microseconds.
///
/// # Safety
/// `client` must come from `rm_client_connect`; the out pointers must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_stats(client: *const Client, lost: *mut u32, keyframe_requests: *mut u32, round_trip_us: *mut u32) {
    let s = unsafe { &*client }.stats();
    unsafe {
        *lost = s.lost;
        *keyframe_requests = s.keyframe_requests;
        *round_trip_us = s.round_trip_us;
    }
}

/// Latest ping round trip in microseconds, or zero without a recent reply.
///
/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_latest_round_trip_us(client: *const Client) -> u32 {
    unsafe { &*client }.latest_round_trip_us().unwrap_or(0)
}

/// Extended WAN transport, reassembly, RTT percentile, and freeze telemetry.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RmWanStats {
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

/// Snapshot extended WAN transport, reassembly, RTT percentile, and freeze statistics into `out`.
/// Returns 1 on success, or 0 if `client` or `out` is null.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_wan_stats(client: *const Client, out: *mut RmWanStats) -> i32 {
    if client.is_null() || out.is_null() {
        return 0;
    }
    let s = unsafe { &*client }.wan_stats();
    unsafe {
        *out = RmWanStats {
            repaired: s.repaired,
            reorder_saved: s.reorder_saved,
            reorder_evicted: s.reorder_evicted,
            ooo_packets: s.ooo_packets,
            last_fragment_spread_us: s.last_fragment_spread_us,
            max_datagram_size: s.max_datagram_size,
            rtt_min_us: s.rtt_min_us,
            rtt_p50_us: s.rtt_p50_us,
            rtt_p95_us: s.rtt_p95_us,
            rtt_jitter_us: s.rtt_jitter_us,
            freeze_ms_total: s.freeze_ms_total,
            freeze_ms_max: s.freeze_ms_max,
            estimated_bps: s.estimated_bps,
            queuing_delay_us: s.queuing_delay_us,
            ecn_ce_events: s.ecn_ce_events,
            nack_sent: s.nack_sent,
            nack_repaired: s.nack_repaired,
        };
    }
    1
}

/// Send display Vsync-phase feedback (next viewer Vsync timestamp on the host session clock,
/// refresh period, and decode/present margin in microseconds) to a host supporting
/// `vsync_phase_v1`. Returns 1 if sent, 0 if unsupported or unavailable. Never blocks.
///
/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_send_vsync(
    client: *const Client,
    next_vsync_host_us: u64,
    period_us: u32,
    margin_us: u32,
) -> i32 {
    if client.is_null() {
        return 0;
    }
    unsafe { &*client }.send_vsync_phase(next_vsync_host_us, period_us, margin_us) as i32
}

/// Send one feature message, as JSON (docs/PROTOCOL.md, "Features": `sound`, `mic`, `camera`,
/// `configure`, `clipboard`, `file_result`). Returns 1, or 0 if it isn't a message the core knows.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `json` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_send_message(client: *const Client, json: *const c_char) -> i32 {
    match Message::parse(unsafe { text(json) }.as_bytes()) {
        Ok(Message::Unknown) | Err(_) => 0,
        Ok(m) => {
            unsafe { &*client }.send_message(m);
            1
        }
    }
}

#[inline]
unsafe fn raw_slice<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if len == 0 || data.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `data` is readable for `len` bytes.
        unsafe { std::slice::from_raw_parts(data, len) }
    }
}

/// Send one packet of this device's microphone (Opus). Never blocks.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `data` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_send_mic(client: *const Client, data: *const u8, len: usize, start: u8, seq: u32, time_us: u64) {
    if client.is_null() {
        return;
    }
    unsafe { &*client }.send_mic(start != 0, seq, time_us, unsafe { raw_slice(data, len) });
}

/// Send one whole frame of this device's camera (H.264 or HEVC, Annex-B). Never blocks.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `data` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_send_camera(client: *const Client, data: *const u8, len: usize, key: u8, time_us: u64) {
    if client.is_null() {
        return;
    }
    unsafe { &*client }.send_camera(unsafe { raw_slice(data, len) }, key != 0, time_us);
}

/// Start sending a blob to the host: `kind` 0x40 clipboard, 0x41 file; `header` its JSON.
/// Write the content with `rm_blob_write`, then `rm_blob_finish` (or `rm_blob_cancel`).
///
/// # Safety
/// `client` must come from `rm_client_connect`; `header` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_blob_open(client: *const Client, kind: u8, header: *const c_char) -> *mut BlobSender {
    Box::into_raw(Box::new(unsafe { &*client }.open_blob(kind, unsafe { text(header) })))
}

/// Send the next piece of a blob. Waits while the network is behind, so never call it from
/// the main thread or from one of the core's callbacks. Returns 0 once the other side is gone.
///
/// # Safety
/// `blob` must come from a `*_blob_open` and not have been finished or cancelled; `data` must
/// be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_blob_write(blob: *const BlobSender, data: *const u8, len: usize) -> i32 {
    if blob.is_null() {
        return 0;
    }
    unsafe { &*blob }.write(unsafe { raw_slice(data, len) }) as i32
}

/// That was all of the blob. Frees it.
///
/// # Safety
/// `blob` must come from a `*_blob_open` and isn't used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_blob_finish(blob: *mut BlobSender) -> i32 {
    unsafe { Box::from_raw(blob) }.finish() as i32
}

/// Give the blob up: the receiver throws away what it has. Frees it.
///
/// # Safety
/// `blob` must come from a `*_blob_open` and isn't used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_blob_cancel(blob: *mut BlobSender) {
    drop(unsafe { Box::from_raw(blob) });
}

macro_rules! input {
    ($(#[$doc:meta])* $name:ident($($arg:ident: $ty:ty),*) => $event:expr) => {
        $(#[$doc])*
        ///
        /// # Safety
        /// `client` must come from `rm_client_connect`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(client: *const Client, $($arg: $ty),*) {
            unsafe { &*client }.send($event);
        }
    };
}

input!(/// The pointer at (x, y), as fractions of the display from its top left.
    rm_client_pointer_to(x: f32, y: f32) => Event::PointerTo { x, y });

/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_pointer_to_tracked(client: *const Client, x: f32, y: f32) -> u64 {
    if client.is_null() {
        return 0;
    }
    unsafe { &*client }.pointer_to_tracked(x, y)
}

input!(/// The pointer moved by (dx, dy) display pixels.
    rm_client_pointer_by(dx: f32, dy: f32) => Event::PointerBy { dx, dy });

/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_pointer_by_tracked(client: *const Client, dx: f32, dy: f32) -> u64 {
    if client.is_null() {
        return 0;
    }
    unsafe { &*client }.pointer_by_tracked(dx, dy)
}

/// Captured FPS mouselook relative pointer motion: sends cumulative unreliable `PointerBy`
/// datagrams even when ordered input preview is enabled (falls back to reliable input on legacy
/// hosts). Never blocks.
///
/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_pointer_by_fps(client: *const Client, dx: f32, dy: f32) {
    if client.is_null() {
        return;
    }
    unsafe { &*client }.pointer_by_fps(dx, dy);
}
fn mouse_button(button: u8) -> Button {
    match button { 1 => Button::Right, 2 => Button::Middle, 3 => Button::Back, 4 => Button::Forward, _ => Button::Left }
}

/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_button_tracked(client: *const Client, button: u8) -> u64 {
    if client.is_null() {
        return 0;
    }
    unsafe { &*client }.button_tracked(mouse_button(button))
}

/// # Safety
/// `client` must come from `rm_client_connect`. Non-null `motion` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_button_at(
    client: *const Client,
    x: f32,
    y: f32,
    button: u8,
    down: u8,
    motion: *mut u64,
) -> u64 {
    unsafe { rm_client_button_at_tracked(client, x, y, button, down, motion, std::ptr::null_mut()) }
}

/// # Safety
/// `client` must come from `rm_client_connect`. Non-null output pointers must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_button_at_tracked(
    client: *const Client,
    x: f32,
    y: f32,
    button: u8,
    down: u8,
    motion: *mut u64,
    sequence: *mut u64,
) -> u64 {
    if client.is_null() {
        if !motion.is_null() { unsafe { motion.write(0) }; }
        if !sequence.is_null() { unsafe { sequence.write(0) }; }
        return 0;
    }
    let client = unsafe { &*client };
    let down = down != 0;
    let (position, id) = client.positioned_edge(x, y, mouse_button(button), down);
    if !motion.is_null() { unsafe { motion.write(position) }; }
    if !sequence.is_null() { unsafe { sequence.write(id) }; }
    if down && client.click_feedback { id } else { 0 }
}
input!(/// A mouse button: 0 left, 1 right, 2 middle, 3 back, 4 forward.
    rm_client_button(button: u8, down: u8) => Event::Button { button: mouse_button(button), down: down != 0 });
input!(/// Scrolling by (dx, dy) display pixels; positive dy moves towards the end of a document.
    rm_client_scroll(dx: f32, dy: f32) => Event::Scroll { dx, dy });
input!(/// A key by USB HID usage (page 7), modifiers included.
    rm_client_key(usage: u16, down: u8) => Event::Key { usage, down: down != 0 });

/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_key_tracked(client: *const Client, usage: u16, down: u8) -> u64 {
    if client.is_null() {
        return 0;
    }
    unsafe { &*client }.send_tracked(Event::Key { usage, down: down != 0 })
}

/// # Safety
/// `client` must come from `rm_client_connect`. A non-null `rtt_us` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_input_clock(client: *const Client, rtt_us: *mut u64) -> u64 {
    if client.is_null() {
        if !rtt_us.is_null() { unsafe { rtt_us.write(0) }; }
        return 0;
    }
    let (host, rtt) = unsafe { &*client }.input_clock().unwrap_or_default();
    if !rtt_us.is_null() {
        unsafe { rtt_us.write(rtt) };
    }
    host
}
input!(/// A finger: phase 0 down, 1 move, 2 up; `slot` tells fingers apart.
    rm_client_touch(phase: u8, slot: u8, x: f32, y: f32) => Event::Touch { phase: match phase { 0 => TouchPhase::Down, 2 => TouchPhase::Up, _ => TouchPhase::Move }, slot, x, y });

/// The pen (docs/PROTOCOL.md, "Pen"): `phase` 0 contact down, 1 move in contact, 2 contact up,
/// 3 hover move, 4 left hover range; `buttons` bit 0 barrel button, bit 1 eraser end; `x`, `y`
/// as fractions of the display; `pressure` 0 to 1; tilt in degrees -90 to 90; `twist` 0 to 359.
/// Returns 0, and sends nothing, when the host doesn't list `pen` in its features (see
/// `rm_client_features`): the caller sends touch or mouse then. Otherwise 1.
///
/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_pen(client: *const Client, phase: u8, buttons: u8, x: f32, y: f32, pressure: f32, tilt_x: f32, tilt_y: f32, twist: f32) -> i32 {
    let client = unsafe { &*client };
    if !client.host_has_pen() {
        return 0;
    }
    let phase = match phase {
        0 => PenPhase::Down,
        1 => PenPhase::Move,
        2 => PenPhase::Up,
        3 => PenPhase::Hover,
        _ => PenPhase::Leave,
    };
    client.send(Event::Pen { phase, buttons, x, y, pressure, tilt_x, tilt_y, twist });
    1
}

/// A game controller's whole state (docs/PROTOCOL.md, "Game controllers"): pad 0 to 3; lags
/// bit 0 connected (clear: that pad was unplugged); uttons in XInput's order (DPAD_UP 0x1,
/// DOWN 0x2, LEFT 0x4, RIGHT 0x8, START 0x10, BACK 0x20, LEFT_THUMB 0x40, RIGHT_THUMB 0x80,
/// LEFT_SHOULDER 0x100, RIGHT_SHOULDER 0x200, GUIDE 0x400, A 0x1000, B 0x2000, X 0x4000, Y 0x8000);
/// triggers 0 to 1; sticks -1 to 1, up and right positive. Send it when it changes, and every
/// 100 ms while anything is off neutral. Returns 0, and sends nothing, when the host doesn't list
/// `gamepad` in its features (see `rm_client_features`). Otherwise 1.
///
/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_gamepad(client: *const Client, pad: u8, flags: u8, buttons: u16, lt: f32, rt: f32, lx: f32, ly: f32, rx: f32, ry: f32) -> i32 {
    let client = unsafe { &*client };
    if !client.host_has_gamepad() {
        return 0;
    }
    client.send(Event::Gamepad { pad, flags, buttons, left_trigger: lt, right_trigger: rt, left_x: lx, left_y: ly, right_x: rx, right_y: ry });
    1
}

/// Register a callback for virtual game controller vibration from the host (`pad` 0..3, `large` /
/// `small` motor intensities 0..255). Called from the core's receive thread.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `on_rumble` must be safe to call with `ctx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_set_rumble_callback(
    client: *const Client,
    on_rumble: Option<extern "C" fn(ctx: *mut c_void, pad: u8, large: u8, small: u8)>,
    ctx: *mut c_void,
) {
    let Some(f) = on_rumble else { return };
    let ctx = ctx as usize;
    unsafe { &*client }.on_rumble(move |pad, large, small| f(ctx as *mut c_void, pad, large, small));
}

input!(/// Which display the pointer events after this are on: 0 the first, 1 the second. Send
    /// it when the pointer goes from one picture to the other.
    rm_client_pointer_on(index: u8) => Event::Display(index));

/// Ask the host for a second display in this session (`on` non-zero), of this size in pixels,
/// or give it back (`on` 0; the size is ignored). Only for hosts with the feature `displays`.
/// Its picture comes to `on_stream2` and `on_frame2`; if the host can't make it, or takes it
/// away, `on_message` gets `{"t":"display","index":1,"on":false,"message":"..."}`. Asking
/// again while it is on changes its size or its side. `side`: which side of the host's other
/// displays it sits on, 0 right, 1 left, 2 above, 3 below.
///
/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_second_display(client: *const Client, on: i32, width: u32, height: u32, scale: f32, refresh: u32, side: u8) {
    let side = match side {
        1 => Side::Left,
        2 => Side::Above,
        3 => Side::Below,
        _ => Side::Right,
    };
    let display = (on != 0).then_some(remoteman_proto::control::Display { width, height, scale, refresh, placement: Default::default(), hdr: HEADROOM.load(std::sync::atomic::Ordering::Relaxed) != 0, headroom: f32::from_bits(HEADROOM.load(std::sync::atomic::Ordering::Relaxed)) });
    unsafe { &*client }.send_message(Message::Display { index: 1, on: on != 0, display, side, message: String::new() });
}

/// Text typed through an on-screen keyboard or input method (UTF-8).
///
/// # Safety
/// `client` must come from `rm_client_connect`; `utf8` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_text(client: *const Client, utf8: *const c_char) {
    unsafe { &*client }.send(Event::Text(unsafe { text(utf8) }));
}

/// Leave and free the client. `on_closed` is called before this returns or shortly after; no
/// callback comes once it has been.
///
/// # Safety
/// `client` must come from `rm_client_connect` and not be used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_close(client: *mut Client) {
    if !client.is_null() {
        unsafe { Box::from_raw(client) }.close();
    }
}

// ---------------------------------------------------------------------------------------------
// The second factor (docs/PROTOCOL.md, "Second factor"), client side.

/// The app's context for [`rm_client_set_second_factor_callback`].
struct AskCtx(*mut c_void);
// SAFETY: as `BitrateCtx`.
unsafe impl Send for AskCtx {}

/// Be told when the host wants a code from an authenticator app (its hello said so, and it sends
/// nothing more until it has one): `on_ask(ctx, left)` with `left` -1 the first time, and after a
/// wrong code the number of tries left. Call `rm_client_second_factor` to answer. If the host is
/// already waiting, `on_ask` is called at once, before this returns (so set it right after
/// `rm_client_connect`). It comes on a core thread; don't call this again from inside it. A null
/// `on_ask` removes it.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `ctx` is passed back to `on_ask`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_set_second_factor_callback(client: *const Client, on_ask: Option<extern "C" fn(ctx: *mut c_void, left: i32)>, ctx: *mut c_void) {
    let client = unsafe { &*client };
    let ctx = AskCtx(ctx);
    match on_ask {
        Some(f) => client.on_second_factor(move |left| {
            let ctx = &ctx;
            f(ctx.0, left.map_or(-1, |n| n as i32));
        }),
        None => client.on_second_factor(|_| {}),
    }
}

/// Whether the host wants a code from an authenticator app: 1 or 0 (what the callback is for).
///
/// # Safety
/// `client` must come from `rm_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_second_factor_wanted(client: *const Client) -> i32 {
    unsafe { &*client }.host_second_factor as i32
}

/// Answer the host's ask: the six digits from the authenticator app; with `remember` non-zero the
/// host need not ask this device for 30 days. Never blocks; a wrong code is answered with another
/// call of the callback, too many with the connection closing ("second_factor: ..." in
/// `on_closed`). 0 sent, -1 bad arguments.
///
/// # Safety
/// `client` must come from `rm_client_connect`; `code` a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_client_second_factor(client: *const Client, code: *const c_char, remember: u8) -> i32 {
    if client.is_null() || code.is_null() {
        return -1;
    }
    unsafe { &*client }.second_factor(&unsafe { text(code) }, remember != 0);
    0
}

// ---------------------------------------------------------------------------------------------
// The host role.

use crate::host::{Accept, ClientInfo, Host, HostHandler, HostOptions, Link};

/// A client that said hello. The strings are valid only during the call.
#[repr(C)]
pub struct RmClientInfo {
    pub name: *const c_char,
    pub fingerprint: *const c_char,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub refresh: u32,
    /// What it decodes, most preferred first: a comma-separated list from `av1`, `hevc444`, `hevc`.
    pub decoders: *const c_char,
    /// Non-zero: it draws the cursor itself.
    pub cursor_apart: u8,
    /// Where its display should sit: 0 an extra display, 1 the main display, 2 the only
    /// display (this computer's own screens off while it is connected).
    pub placement: u8,
    /// Non-zero: its screen can show HDR, `headroom` times brighter than its SDR white.
    pub hdr: u8,
    pub headroom: f32,
}

/// The host's answer, filled in by `on_client`.
#[repr(C)]
pub struct RmAccept {
    /// 0 HEVC, 1 AV1.
    pub codec: u8,
    pub depth: u8,
    /// 420 or 444.
    pub chroma: u16,
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    /// 0 BT.709, 1 BT.2020 PQ.
    pub hdr: u8,
    /// When refusing: why, as a C string the client is shown.
    pub refuse: [c_char; 200],
    /// With `hdr` 1: where SDR white sits in the signal and the brightest this display may
    /// go, in nits (0: the usual, 203 and 1000). (Added last.)
    pub sdr_white: u32,
    pub peak: u32,
}

/// One input event, as docs/PROTOCOL.md numbers them. Fields that a type doesn't use are zero.
#[repr(C)]
pub struct RmInput {
    /// 1 pointer to (x, y as fractions), 2 pointer by (x, y in pixels), 3 button, 4 scroll
    /// (x, y in pixels), 5 key, 6 touch (x, y as fractions), 7 text, 8 display, 9 pen, 10 game controller.
    pub kind: u8,
    /// 0 left, 1 right, 2 middle.
    pub button: u8,
    pub down: u8,
    /// 0 down, 1 move, 2 up.
    pub phase: u8,
    pub slot: u8,
    /// A USB HID usage on page 7.
    pub usage: u16,
    pub x: f32,
    pub y: f32,
    /// UTF-8, valid only during the call; null unless `kind` is 7.
    pub text: *const c_char,
    /// Appended for kind 9 (pen): `phase` 0 contact down, 1 move, 2 up, 3 hover, 4 left range;
    /// `button` the buttons byte (bit 0 barrel, bit 1 eraser); `x`, `y` fractions; `pressure`
    /// 0 to 1; tilt in degrees; `twist` 0 to 359. Zero for every other kind.
    pub pressure: f32,
    pub tilt_x: f32,
    pub tilt_y: f32,
    pub twist: f32,
    /// Appended for kind 10 (game controller): `slot` the pad (0 to 3), `down` the flags (bit 0
    /// connected), `usage` the buttons (XInput's mask), `x`, `y` the left stick, and these
    /// the right stick and the triggers. Zero for every other kind.
    pub right_x: f32,
    pub right_y: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
}

/// The host program's callbacks, all called on one thread of the core's, one at a time. They
/// may block.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RmHostCallbacks {
    pub ctx: *mut c_void,
    /// Return non-zero having filled `accept` and started the picture, or zero having written
    /// a reason into `accept.refuse`.
    pub on_client: Option<extern "C" fn(ctx: *mut c_void, client: *const RmClientInfo, accept: *mut RmAccept) -> i32>,
    pub on_keyframe: Option<extern "C" fn(ctx: *mut c_void)>,
    pub on_input: Option<extern "C" fn(ctx: *mut c_void, input: *const RmInput)>,
    pub on_client_left: Option<extern "C" fn(ctx: *mut c_void)>,
    /// One of the client's feature messages, as its JSON, valid only during the call.
    pub on_message: Option<extern "C" fn(ctx: *mut c_void, json: *const c_char)>,
    /// One packet of the client's microphone (Opus), valid only during the call.
    pub on_mic: Option<extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, start: u8, seq: u32, time_us: u64)>,
    /// One whole frame of the client's camera, in order and decodable, valid only during the call.
    pub on_camera: Option<extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, key: u8, number: u32, time_us: u64)>,
    /// A blob from the client: as the client's `on_blob`.
    pub on_blob: Option<OnBlob>,
}

// SAFETY: the host program promises its context may be used from the core's handler thread.
unsafe impl Send for RmHostCallbacks {}

fn mode_name(m: &Mode) -> &'static str {
    match (m.codec, m.chroma, m.depth) {
        (Codec::Av1, _, 8) => "av1_8",
        (Codec::Av1, _, _) => "av1",
        (Codec::Hevc, Chroma::C444, _) => "hevc444",
        (Codec::Hevc, Chroma::C420, 8) => "hevc_8",
        (Codec::Hevc, Chroma::C420, _) => "hevc",
    }
}

fn format_decoders(modes: &[Mode]) -> String {
    modes.iter().map(mode_name).collect::<Vec<_>>().join(",")
}

impl HostHandler for RmHostCallbacks {
    fn connected(&mut self, client: &ClientInfo, _link: Link) -> Result<Accept, String> {
        let Some(f) = self.on_client else { return Err("this host takes no clients".into()) };
        let c = |s: &str| CString::new(s.replace('\0', " ")).unwrap_or_default();
        let (name, fingerprint) = (c(&client.name), c(&client.fingerprint));
        let decoders = c(&format_decoders(&client.decoders));
        let info = RmClientInfo {
            name: name.as_ptr(),
            fingerprint: fingerprint.as_ptr(),
            width: client.display.width,
            height: client.display.height,
            scale: client.display.scale,
            refresh: client.display.refresh,
            decoders: decoders.as_ptr(),
            cursor_apart: client.cursor as u8,
            placement: client.display.placement as u8,
            hdr: client.display.hdr as u8,
            headroom: client.display.headroom,
        };
        let mut a = RmAccept { codec: 0, depth: 10, chroma: 420, width: 0, height: 0, refresh: 0, hdr: 0, refuse: [0; 200], sdr_white: 0, peak: 0 };
        if f(self.ctx, &info, &mut a) == 0 {
            a.refuse[199] = 0;
            // SAFETY: terminated just above.
            let why = unsafe { CStr::from_ptr(a.refuse.as_ptr()) }.to_string_lossy().into_owned();
            return Err(if why.is_empty() { "the host refused".into() } else { why });
        }
        Ok(accepted(&a))
    }

    fn keyframe(&mut self) {
        if let Some(f) = self.on_keyframe {
            f(self.ctx);
        }
    }

    fn input(&mut self, event: Event) {
        let Some(f) = self.on_input else { return };
        let mut i = RmInput { kind: 0, button: 0, down: 0, phase: 0, slot: 0, usage: 0, x: 0.0, y: 0.0, text: std::ptr::null(), pressure: 0.0, tilt_x: 0.0, tilt_y: 0.0, twist: 0.0, right_x: 0.0, right_y: 0.0, left_trigger: 0.0, right_trigger: 0.0 };
        let mut text = None;
        match event {
            Event::PointerTo { x, y } => (i.kind, i.x, i.y) = (1, x, y),
            Event::ButtonAt { x, y, button, down } => {
                self.input(Event::PointerTo { x, y });
                self.input(Event::Button { button, down });
                return;
            }
            Event::PointerBy { dx, dy } => (i.kind, i.x, i.y) = (2, dx, dy),
            Event::Button { button, down } => (i.kind, i.button, i.down) = (3, button as u8, down as u8),
            Event::Scroll { dx, dy } => (i.kind, i.x, i.y) = (4, dx, dy),
            Event::Key { usage, down } => (i.kind, i.usage, i.down) = (5, usage, down as u8),
            Event::Touch { phase, slot, x, y } => (i.kind, i.phase, i.slot, i.x, i.y) = (6, phase as u8, slot, x, y),
            Event::Pen { phase, buttons, x, y, pressure, tilt_x, tilt_y, twist } => {
                (i.kind, i.phase, i.button, i.x, i.y) = (9, phase as u8, buttons, x, y);
                (i.pressure, i.tilt_x, i.tilt_y, i.twist) = (pressure, tilt_x, tilt_y, twist);
            }
            Event::Gamepad { pad, flags, buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } => {
                (i.kind, i.slot, i.down, i.usage, i.x, i.y) = (10, pad, flags, buttons, left_x, left_y);
                (i.right_x, i.right_y, i.left_trigger, i.right_trigger) = (right_x, right_y, left_trigger, right_trigger);
            }
            Event::Text(s) => {
                i.kind = 7;
                text = Some(CString::new(s.replace('\0', " ")).unwrap_or_default());
            }
            // Which display the pointer is on (`slot`: 0 the first, 1 the second).
            Event::Display(index) => (i.kind, i.slot) = (8, index),
        }
        if let Some(t) = &text {
            i.text = t.as_ptr();
        }
        f(self.ctx, &i);
    }

    fn message(&mut self, message: &Message) {
        if let Some(f) = self.on_message {
            give_message(f, self.ctx, message);
        }
    }

    fn mic(&mut self, p: &Packet) {
        if let Some(f) = self.on_mic {
            f(self.ctx, p.data.as_ptr(), p.data.len(), p.start as u8, p.seq, p.time_us);
        }
    }

    fn camera(&mut self, frame: &Frame) {
        if let Some(f) = self.on_camera {
            f(self.ctx, frame.data.as_ptr(), frame.data.len(), frame.key as u8, frame.number, frame.capture_us);
        }
    }

    fn blob(&mut self, event: &BlobEvent) {
        if let Some(f) = self.on_blob {
            give_blob(f, self.ctx, event);
        }
    }

    fn left(&mut self) {
        if let Some(f) = self.on_client_left {
            f(self.ctx);
        }
    }
}

fn accepted(a: &RmAccept) -> Accept {
    let depth = match a.depth {
        8 => 8,
        0 => 10,
        d => d,
    };
    Accept {
        mode: Mode { codec: if a.codec == 1 { Codec::Av1 } else { Codec::Hevc }, chroma: if a.chroma == 444 { Chroma::C444 } else { Chroma::C420 }, depth },
        width: a.width,
        height: a.height,
        refresh: a.refresh,
        colour: if a.hdr != 0 { "bt2020-pq" } else { "bt709" }.into(),
        sdr_white: a.sdr_white,
        peak: a.peak,
    }
}

/// Send one feature message to the client, as JSON (`sound_format`, `camera_keyframe`,
/// `status`, `file_result`). Returns 1, or 0 if no client is connected or the core doesn't
/// know the message.
///
/// # Safety
/// `host` must come from `rm_host_start`; `json` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_send_message(host: *const Host, json: *const c_char) -> i32 {
    match (unsafe { &*host }.link(), Message::parse(unsafe { text(json) }.as_bytes())) {
        (_, Ok(Message::Unknown) | Err(_)) | (None, _) => 0,
        (Some(l), Ok(m)) => {
            l.send_message(m);
            1
        }
    }
}

/// Send one packet of the desktop's sound (Opus). Never blocks.
///
/// # Safety
/// `host` must come from `rm_host_start`; `data` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_send_sound(host: *const Host, data: *const u8, len: usize, start: u8, seq: u32, time_us: u64) {
    if host.is_null() {
        return;
    }
    if let Some(l) = unsafe { &*host }.link() {
        l.send_sound(start != 0, seq, time_us, unsafe { raw_slice(data, len) });
    }
}

/// Start sending a blob to the client; as `rm_client_blob_open`. Null if no client is connected.
///
/// # Safety
/// `host` must come from `rm_host_start`; `header` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_blob_open(host: *const Host, kind: u8, header: *const c_char) -> *mut BlobSender {
    match unsafe { &*host }.link() {
        Some(l) => Box::into_raw(Box::new(l.open_blob(kind, unsafe { text(header) }))),
        None => std::ptr::null_mut(),
    }
}

/// The picture starts afresh as `accept` says (another size after a `configure`, another
/// codec): the next frame sent must be a keyframe, and frames count from 0 again. Returns 1 if
/// a client is connected.
///
/// # Safety
/// `host` must come from `rm_host_start`; `accept` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_restart(host: *const Host, accept: *const RmAccept) -> i32 {
    match unsafe { &*host }.link() {
        Some(l) => l.restart(accepted(unsafe { &*accept })) as i32,
        None => 0,
    }
}

/// The second display's picture starts (or starts afresh) as `accept` says, after the client
/// asked with a `display` message (which comes to `on_message`): the client is told, the next
/// frame given to `rm_host_send_frame2` must be a keyframe, and its frames count from 0.
/// Returns 1 if a client is connected.
///
/// # Safety
/// `host` must come from `rm_host_start`; `accept` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_second_start(host: *const Host, accept: *const RmAccept) -> i32 {
    match unsafe { &*host }.link() {
        Some(l) => l.second().restart(accepted(unsafe { &*accept })) as i32,
        None => 0,
    }
}

/// One encoded frame of the second display: as `rm_host_send_frame`, from that display's own
/// encoder thread.
///
/// # Safety
/// `host` must come from `rm_host_start`; `data` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_send_frame2(host: *const Host, data: *const u8, len: usize, key: u8, capture_us: u64) -> i32 {
    if host.is_null() {
        return 0;
    }
    match unsafe { &*host }.link() {
        Some(l) => l.second().send_frame(unsafe { raw_slice(data, len) }, key != 0, capture_us) as i32,
        None => 0,
    }
}

/// The second display is gone: it could not be made, the host took it away, or the client
/// gave it back (then this is not needed, and does no harm). `message` says why, for the
/// client to show; null for nothing. Send no more of its frames after this. Returns 1 if a
/// client is connected.
///
/// # Safety
/// `host` must come from `rm_host_start`; `message` must be null or a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_second_stop(host: *const Host, message: *const c_char) -> i32 {
    match unsafe { &*host }.link() {
        Some(l) => {
            let message = if message.is_null() { String::new() } else { unsafe { text(message) } };
            l.send_message(Message::Display { index: 1, on: false, display: None, side: Side::Right, message });
            1
        }
        None => 0,
    }
}

/// Start a host listening on `listen` ("0.0.0.0:7791"). `state_dir` holds its identity and the
/// devices it trusts; `name` and `os` ("macos", "linux") are shown on clients; `features` is a
/// comma-separated list of what it can do ("video,input,cursor"). With `pair` non-zero the next
/// unknown device is let in and remembered. Returns null on failure, with the reason in `err`.
///
/// # Safety
/// The strings must be valid C strings and `err` a writable buffer of `err_len` bytes (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_start(
    listen: *const c_char,
    state_dir: *const c_char,
    name: *const c_char,
    os: *const c_char,
    features: *const c_char,
    pair: i32,
    callbacks: RmHostCallbacks,
    err: *mut c_char,
    err_len: usize,
) -> *mut Host {
    let (listen, state, name, os, features) = unsafe { (text(listen), text(state_dir), text(name), text(os), text(features)) };
    let listen = match listen.parse() {
        Ok(a) => a,
        Err(_) => {
            report(err, err_len, &format!("{listen} isn't an address and port"));
            return std::ptr::null_mut();
        }
    };
    let features = features.split(',').map(str::trim).filter(|f| !f.is_empty()).map(str::to_owned).collect();
    match Host::start(HostOptions { listen, state: PathBuf::from(state), name, os, features, pair: pair != 0, input_mode: Default::default(), test_drop_one_in: None, wan_relay: None }, callbacks) {
        Ok(h) => Box::into_raw(Box::new(h)),
        Err(e) => {
            report(err, err_len, &format!("{e:#}"));
            std::ptr::null_mut()
        }
    }
}

/// "address:port\tfingerprint" of this host, copied into `out`.
///
/// # Safety
/// `host` must come from `rm_host_start`; `out` must be writable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_info(host: *const Host, out: *mut c_char, len: usize) {
    let h = unsafe { &*host };
    report(out, len, &format!("{}\t{}", h.address, h.fingerprint));
}

/// The devices this host trusts, as JSON copied into `out`:
/// `[{"fingerprint":"...","name":"...","connected":false}]`, in the order they were paired.
/// Returns the length of the whole text; if that is `len` or more, it was cut short: call
/// again with a larger buffer.
///
/// # Safety
/// `host` must come from `rm_host_start`; `out` must be writable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_devices(host: *const Host, out: *mut c_char, len: usize) -> usize {
    let json = serde_json::to_string(&unsafe { &*host }.devices()).unwrap_or_else(|_| "[]".into());
    report(out, len, &json);
    json.len()
}

/// Stop trusting the device with this fingerprint. It is dropped if it is the one connected
/// and refused from now on until paired again. 1 done, 0 it wasn't trusted, -1 the list
/// couldn't be saved.
///
/// # Safety
/// `host` must come from `rm_host_start`; `fingerprint` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_revoke(host: *const Host, fingerprint: *const c_char) -> i32 {
    let fingerprint = unsafe { text(fingerprint) };
    match unsafe { &*host }.revoke(&fingerprint) {
        Ok(was) => was as i32,
        Err(_) => -1,
    }
}

/// Drop the connected client and keep listening. It stays trusted. 1 if there was one.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_drop_client(host: *const Host) -> i32 {
    unsafe { &*host }.drop_client() as i32
}

/// Change what this host can do while it runs: `features` as for `rm_host_start`
/// ("video,input,cursor"). The next client's hello says so and the connected one gets a
/// `features` message; nothing is restarted and the client stays.
///
/// # Safety
/// `host` must come from `rm_host_start`; `features` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_set_features(host: *const Host, features: *const c_char) {
    let list = unsafe { text(features) }.split(',').map(str::trim).filter(|f| !f.is_empty()).map(str::to_owned).collect();
    unsafe { &*host }.set_features(list);
}

/// The host program's own context for [`rm_host_set_bitrate_callback`], which the core may use
/// from its handler thread.
struct BitrateCtx(*mut c_void);
// SAFETY: the host program promises its context may be used from the core's handler thread
// (as with `RmHostCallbacks`).
unsafe impl Send for BitrateCtx {}

/// Have the core follow the network with the picture's bitrate: when the client reports lost
/// frames the core calls `on_bitrate` with a lower target in bits a second, and with higher ones
/// after a clean stretch, never above the client's ceiling (`configure`) or `default_bps`, what
/// the host encodes at when the client set none (0: nothing is followed until it sets one).
/// The call comes on the core's handler thread, one at a time with the other callbacks; change
/// the encoder's rate live, without a keyframe. The core sends the client `status` itself. Call
/// it any time after `rm_host_start`; it takes effect from the next client, and a null
/// `on_bitrate` does nothing. Hosts that never call this keep encoding at what they chose.
///
/// # Safety
/// `host` must come from `rm_host_start`; `ctx` is passed back to `on_bitrate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_set_bitrate_callback(host: *const Host, default_bps: u32, on_bitrate: Option<extern "C" fn(ctx: *mut c_void, bits_per_second: u32)>, ctx: *mut c_void) {
    let Some(f) = on_bitrate else { return };
    let ctx = BitrateCtx(ctx);
    unsafe { &*host }.set_bitrate_hook(default_bps, move |bps| {
        let ctx = &ctx;
        f(ctx.0, bps);
    });
}

/// The host program's own context for [`rm_host_set_wan_callbacks`], invoked on the core's
/// handler thread.
struct WanCtx(*mut c_void);
// SAFETY: the host program promises its context may be used from the core's handler thread
// (as with `RmHostCallbacks` and `BitrateCtx`).
unsafe impl Send for WanCtx {}

/// Register optional WAN gaming callbacks on `host`: interactive gaming mode changes
/// (`on_gaming`), live path RTT updates in microseconds (`on_rtt_us`), and viewer display
/// Vsync-phase feedback (`on_vsync`). Each function pointer may independently be null; passing
/// all nulls removes the callbacks. Invoked on the core's handler thread in turn with all other
/// host callbacks; takes effect immediately.
///
/// # Safety
/// `host` must come from `rm_host_start` (or be null); `ctx` is passed back to each non-null callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_set_wan_callbacks(
    host: *const Host,
    on_gaming: Option<extern "C" fn(ctx: *mut c_void, on: u8)>,
    on_rtt_us: Option<extern "C" fn(ctx: *mut c_void, rtt_us: u64)>,
    on_vsync: Option<extern "C" fn(ctx: *mut c_void, next_vsync_host_us: u64, period_us: u32, margin_us: u32)>,
    ctx: *mut c_void,
) {
    if host.is_null() {
        return;
    }
    let gaming: Option<Box<dyn FnMut(bool) + Send>> = on_gaming.map(|f| {
        let ctx = WanCtx(ctx);
        Box::new(move |on: bool| {
            let ctx = &ctx;
            f(ctx.0, on as u8);
        }) as Box<dyn FnMut(bool) + Send>
    });
    let rtt_us: Option<Box<dyn FnMut(u64) + Send>> = on_rtt_us.map(|f| {
        let ctx = WanCtx(ctx);
        Box::new(move |us: u64| {
            let ctx = &ctx;
            f(ctx.0, us);
        }) as Box<dyn FnMut(u64) + Send>
    });
    let vsync: Option<Box<dyn FnMut(crate::media::VsyncDatagram) + Send>> = on_vsync.map(|f| {
        let ctx = WanCtx(ctx);
        Box::new(move |phase: crate::media::VsyncDatagram| {
            let ctx = &ctx;
            f(ctx.0, phase.next_vsync_host_us, phase.period_us, phase.margin_us);
        }) as Box<dyn FnMut(crate::media::VsyncDatagram) + Send>
    });
    unsafe { &*host }.set_wan_hooks(gaming, rtt_us, vsync);
}

/// What one device may do: each field 1 allowed, 0 not (`input` 0 is view-only).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RmPermissions {
    pub input: u8,
    pub clipboard: u8,
    pub files: u8,
    pub sound: u8,
    pub mic: u8,
    pub camera: u8,
}

/// What the device with this fingerprint may do, written to `out` (everything allowed for a
/// device nobody restricted). Returns 1, or 0 if `host`, `fingerprint` or `out` is null.
///
/// # Safety
/// `host` must come from `rm_host_start`; `fingerprint` a valid C string; `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_get_permissions(host: *const Host, fingerprint: *const c_char, out: *mut RmPermissions) -> i32 {
    if host.is_null() || fingerprint.is_null() || out.is_null() {
        return 0;
    }
    let p = unsafe { &*host }.permissions(&unsafe { text(fingerprint) });
    unsafe {
        *out = RmPermissions { input: p.input as u8, clipboard: p.clipboard as u8, files: p.files as u8, sound: p.sound as u8, mic: p.mic as u8, camera: p.camera as u8 };
    }
    1
}

/// Change what a device may do; kept across restarts, and applied at once to the connected
/// device, which is sent a `features` message. Returns 1 done, 0 a null argument, -1 it
/// couldn't be saved.
///
/// # Safety
/// `host` must come from `rm_host_start`; `fingerprint` a valid C string; `permissions` readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_set_permissions(host: *const Host, fingerprint: *const c_char, permissions: *const RmPermissions) -> i32 {
    if host.is_null() || fingerprint.is_null() || permissions.is_null() {
        return 0;
    }
    let p = unsafe { *permissions };
    let p = crate::permissions::Permissions { input: p.input != 0, clipboard: p.clipboard != 0, files: p.files != 0, sound: p.sound != 0, mic: p.mic != 0, camera: p.camera != 0 };
    match unsafe { &*host }.set_permissions(&unsafe { text(fingerprint) }, p) {
        Ok(()) => 1,
        Err(_) => -1,
    }
}

/// The last `max` lines of the connection log as a JSON array, oldest first:
/// `[{"time":"2026-11-19T10:15:00Z","event":"connected","name":"...","fingerprint":"...",
/// "address":"1.2.3.4:5","duration":12,"reason":"..."}]` (`event`: `paired`, `connected`,
/// `left`, `refused`; `duration` only with `left`, `reason` only when known). The caller
/// frees it with `rm_string_free`.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_connections_json(host: *const Host, max: usize) -> *mut c_char {
    let json = if host.is_null() { "[]".to_owned() } else { serde_json::to_string(&unsafe { &*host }.connections(max)).unwrap_or_else(|_| "[]".into()) };
    CString::new(json).unwrap_or_default().into_raw()
}

/// Free a string returned by `rm_host_connections_json`. Null is fine.
///
/// # Safety
/// `s` must be such a string, not freed before.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(unsafe { CString::from_raw(s) });
    }
}

/// The host program's own context for [`rm_host_set_notice_callback`].
struct NoticeCtx(*mut c_void);
// SAFETY: as `BitrateCtx`.
unsafe impl Send for NoticeCtx {}

/// Have the core call `on_notice` when a device is `paired`, `connected` or `refused`, with
/// the event as one line of JSON (as in `rm_host_connections_json`), valid only during the
/// call. It comes on the core's handler thread, in turn with the other callbacks. A null
/// `on_notice` removes the callback.
///
/// # Safety
/// `host` must come from `rm_host_start`; `ctx` is passed back to `on_notice`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_set_notice_callback(host: *const Host, on_notice: Option<extern "C" fn(ctx: *mut c_void, json: *const c_char)>, ctx: *mut c_void) {
    let host = unsafe { &*host };
    let Some(f) = on_notice else {
        host.clear_notice_hook();
        return;
    };
    let ctx = NoticeCtx(ctx);
    host.set_notice_hook(move |event| {
        let ctx = &ctx;
        if let Ok(json) = CString::new(serde_json::to_string(event).unwrap_or_default().replace('\0', " ")) {
            f(ctx.0, json.as_ptr());
        }
    });
}

/// Let the next unknown device in (it is remembered, and pairing turns itself off), or stop.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_set_pairing(host: *const Host, on: i32) {
    unsafe { &*host }.set_pairing(on != 0);
}

/// Whether pairing is on.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_pairing(host: *const Host) -> i32 {
    unsafe { &*host }.pairing() as i32
}

/// Whether a new device waits for this host's owner before it is trusted (off to begin with:
/// it is trusted as soon as it connects while pairing is on). With it on, a device that
/// comes while pairing is on is held: `rm_host_pending` says who and with what code, and
/// `rm_host_decide` answers.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_set_confirm(host: *const Host, on: i32) {
    unsafe { &*host }.set_confirm(on != 0);
}

/// The device waiting to be confirmed, as JSON copied into `out`:
/// `{"name":"...","fingerprint":"...","code":"123 456","seconds":42}` (`seconds`: how long
/// the owner still has). Returns the JSON's length, so a result of `len` or more means it was
/// cut short; 0, and an empty string, when no device is waiting.
///
/// # Safety
/// `host` must come from `rm_host_start`; `out` must be writable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_pending(host: *const Host, out: *mut c_char, len: usize) -> usize {
    let json = unsafe { &*host }.pending().and_then(|p| serde_json::to_string(&p).ok()).unwrap_or_default();
    report(out, len, &json);
    json.len()
}

/// Answer for the waiting device: trust it from now on (1), or turn it away (0). Returns 1 if
/// a device was waiting, 0 if none was.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_decide(host: *const Host, accept: i32) -> i32 {
    unsafe { &*host }.decide(accept != 0) as i32
}

/// The connected client's session clock in microseconds, to stamp frames with at capture; 0
/// when no client is connected.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_now_us(host: *const Host) -> u64 {
    unsafe { &*host }.link().map_or(0, |l| l.now_us().max(1))
}

/// Send one encoded frame to the connected client. Waits while the network is behind, so call
/// it from the encoder's thread, never the main one. Returns 1 if it was taken, 0 if no client
/// is connected.
///
/// # Safety
/// `host` must come from `rm_host_start`; `data` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_send_frame(host: *const Host, data: *const u8, len: usize, key: u8, capture_us: u64) -> i32 {
    if host.is_null() {
        return 0;
    }
    match unsafe { &*host }.link() {
        Some(l) => l.send_frame(unsafe { raw_slice(data, len) }, key != 0, capture_us) as i32,
        None => 0,
    }
}

/// As rm_host_send_frame, with encoder timestamps on the host's monotonic clock.
///
/// # Safety
/// `host` must come from `rm_host_start`; `data` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_send_frame_timed(
    host: *const Host, data: *const u8, len: usize, key: u8, capture_us: u64, encode_start_us: u64, encode_end_us: u64,
) -> i32 {
    let Some(link) = unsafe { &*host }.link() else { return 0 };
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    link.send_frame_with_timing(bytes, key != 0, false, capture_us, Some(encode_start_us..encode_end_us)) as i32
}

/// The cursor's image changed: `width * height * 4` bytes of premultiplied RGBA, rows top to
/// bottom, hotspot in its pixels. `width` 0: no cursor. Only for clients that asked
/// (`cursor_apart`).
///
/// # Safety
/// `host` must come from `rm_host_start`; `rgba` must be readable for `width * height * 4` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_cursor_shape(host: *const Host, rgba: *const u8, width: u32, height: u32, hot_x: i32, hot_y: i32) {
    if host.is_null() {
        return;
    }
    const MAX_CURSOR_DIM: u32 = 512;
    if let Some(l) = unsafe { &*host }.link() {
        let Some(n) = (width <= MAX_CURSOR_DIM && height <= MAX_CURSOR_DIM)
            .then(|| (width as usize).checked_mul(height as usize)?.checked_mul(4))
            .flatten()
        else {
            return;
        };
        let rgba = if n == 0 || rgba.is_null() { Vec::new() } else { unsafe { raw_slice(rgba, n) }.to_vec() };
        l.cursor_shape(CursorShape { width, height, hot_x, hot_y, rgba });
    }
}

/// Where the cursor is, as fractions of the display; `visible` 0 when it isn't on it.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_cursor_at(host: *const Host, x: f32, y: f32, visible: u8) {
    if let Some(l) = unsafe { &*host }.link() {
        l.cursor_at(x, y, visible != 0);
    }
}

/// Stop listening, drop the client, and free the host.
///
/// # Safety
/// `host` must come from `rm_host_start` and not be used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_stop(host: *mut Host) {
    if !host.is_null() {
        unsafe { Box::from_raw(host) }.stop();
    }
}

/// Whether the host asks devices for a code from an authenticator app: -1 no, else how many
/// devices are remembered (told "don't ask again" and not yet expired).
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_second_factor(host: *const Host) -> i32 {
    unsafe { &*host }.second_factor().map_or(-1, |s| s.remembered as i32)
}

/// Start turning the second factor on: makes a secret and copies "secret\tgrouped\turi" into
/// `out` (base32; the same in groups of four; the `otpauth://` link for a QR code). It is
/// asked for only after `rm_host_confirm_second_factor` has had a right code. 0 done, -1 failed
/// (it is on already: turn it off first).
///
/// # Safety
/// `host` must come from `rm_host_start`; `out` writable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_enable_second_factor(host: *const Host, out: *mut c_char, len: usize) -> i32 {
    match unsafe { &*host }.enable_second_factor() {
        Ok(s) => {
            report(out, len, &format!("{}\t{}\t{}", s.secret, s.grouped, s.uri));
            0
        }
        Err(_) => -1,
    }
}

/// The code the app shows: if it is right the second factor is on from now (1), else 0.
///
/// # Safety
/// `host` must come from `rm_host_start`; `code` a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_confirm_second_factor(host: *const Host, code: *const c_char) -> i32 {
    unsafe { &*host }.confirm_second_factor(&unsafe { text(code) }) as i32
}

/// Turn the second factor off (the secret and the remembered devices are thrown away). 0 or -1.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_disable_second_factor(host: *const Host) -> i32 {
    unsafe { &*host }.disable_second_factor().map_or(-1, |_| 0)
}

/// Ask every device for a code again, even those told "don't ask again". 0 or -1.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_forget_remembered(host: *const Host) -> i32 {
    unsafe { &*host }.forget_remembered().map_or(-1, |_| 0)
}

/// What happens when a device connects while another is using this computer: 0 it takes over
/// (the default), 1 it watches, 2 it can control too. Takes effect for the next connection and
/// is kept with the host's state. Other values do nothing. The host program hears of the first
/// device only: a device that joined is fanned out to inside the core.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_set_second_device(host: *const Host, mode: u8) {
    if let Some(mode) = crate::host::SecondDevice::from_u8(mode) {
        unsafe { &*host }.set_second_device(mode);
    }
}

/// The setting of `rm_host_set_second_device`: 0, 1 or 2.
///
/// # Safety
/// `host` must come from `rm_host_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_second_device(host: *const Host) -> u8 {
    unsafe { &*host }.second_device() as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    #[test]
    fn decoder_tokens_roundtrip_8bit_and_10bit_and_accept_depth_8() {
        let input = "av1_8,hevc_8,av1,hevc444,hevc";
        let modes = parse_decoders(input).expect("valid decoder tokens");
        assert_eq!(
            modes,
            vec![
                Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 },
                Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 },
                Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
                Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
                Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
            ]
        );
        assert_eq!(format_decoders(&modes), input);
        assert!(parse_decoders("av1_8,bogus").is_err());

        let base = RmAccept {
            codec: 0,
            depth: 8,
            chroma: 420,
            width: 1920,
            height: 1080,
            refresh: 120,
            hdr: 0,
            refuse: [0; 200],
            sdr_white: 0,
            peak: 0,
        };
        assert_eq!(accepted(&base).mode, Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 });

        let d10 = RmAccept { codec: 1, depth: 10, ..base };
        assert_eq!(accepted(&d10).mode, Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 });

        let d0 = RmAccept { depth: 0, ..base };
        assert_eq!(accepted(&d0).mode.depth, 10);
    }

    #[test]
    fn rm_host_set_wan_callbacks_delivers_gaming_rtt_and_vsync_over_ffi() {
        struct FfiTestCtx {
            seen_decoders: Mutex<Option<String>>,
            gaming: Mutex<Vec<u8>>,
            rtt_us: Mutex<Vec<u64>>,
            vsync: Mutex<Vec<(u64, u32, u32)>>,
        }

        extern "C" fn on_client(
            ctx: *mut c_void,
            client: *const RmClientInfo,
            accept: *mut RmAccept,
        ) -> i32 {
            let state = unsafe { &*ctx.cast::<FfiTestCtx>() };
            let info = unsafe { &*client };
            let dec = unsafe { text(info.decoders) };
            *state.seen_decoders.lock().unwrap() = Some(dec);
            let acc = unsafe { &mut *accept };
            acc.codec = 0;
            acc.depth = 8;
            acc.chroma = 420;
            acc.width = info.width;
            acc.height = info.height;
            acc.refresh = info.refresh;
            acc.hdr = 0;
            1
        }
        extern "C" fn on_gaming(ctx: *mut c_void, on: u8) {
            let state = unsafe { &*ctx.cast::<FfiTestCtx>() };
            state.gaming.lock().unwrap().push(on);
        }
        extern "C" fn on_rtt_us(ctx: *mut c_void, rtt_us: u64) {
            let state = unsafe { &*ctx.cast::<FfiTestCtx>() };
            state.rtt_us.lock().unwrap().push(rtt_us);
        }
        extern "C" fn on_vsync(
            ctx: *mut c_void,
            next_vsync_host_us: u64,
            period_us: u32,
            margin_us: u32,
        ) {
            let state = unsafe { &*ctx.cast::<FfiTestCtx>() };
            state.vsync.lock().unwrap().push((next_vsync_host_us, period_us, margin_us));
        }

        struct ClientWatcher(mpsc::Sender<StreamInfo>);
        impl Handler for ClientWatcher {
            fn stream(&mut self, info: &StreamInfo) {
                let _ = self.0.send(info.clone());
            }
            fn frame(&mut self, _: &Frame, _: Option<i64>) {}
            fn closed(&mut self, _: &str) {}
        }

        // Null host pointer is safely ignored.
        unsafe {
            rm_host_set_wan_callbacks(
                std::ptr::null(),
                Some(on_gaming),
                Some(on_rtt_us),
                Some(on_vsync),
                std::ptr::null_mut(),
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let host_dir = CString::new(dir.path().join("host").to_str().unwrap()).unwrap();
        let listen = CString::new("127.0.0.1:0").unwrap();
        let name = CString::new("ffi-wan-host").unwrap();
        let os = CString::new("macos").unwrap();
        let features = CString::new("video,input,configure").unwrap();
        let mut err = [0 as c_char; 256];

        let state = Arc::new(FfiTestCtx {
            seen_decoders: Mutex::new(None),
            gaming: Mutex::new(Vec::new()),
            rtt_us: Mutex::new(Vec::new()),
            vsync: Mutex::new(Vec::new()),
        });
        let ctx_ptr = Arc::as_ptr(&state) as *mut c_void;

        let callbacks = RmHostCallbacks {
            ctx: ctx_ptr,
            on_client: Some(on_client),
            on_keyframe: None,
            on_input: None,
            on_client_left: None,
            on_message: None,
            on_mic: None,
            on_camera: None,
            on_blob: None,
        };

        let host = unsafe {
            rm_host_start(
                listen.as_ptr(),
                host_dir.as_ptr(),
                name.as_ptr(),
                os.as_ptr(),
                features.as_ptr(),
                1,
                callbacks,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        assert!(!host.is_null(), "rm_host_start failed");

        unsafe {
            rm_host_set_wan_callbacks(
                host,
                Some(on_gaming),
                Some(on_rtt_us),
                Some(on_vsync),
                ctx_ptr,
            );
        }

        let mut info_buf = [0 as c_char; 256];
        unsafe { rm_host_info(host, info_buf.as_mut_ptr(), info_buf.len()) };
        let info = unsafe { CStr::from_ptr(info_buf.as_ptr()) }.to_str().unwrap();
        let addr = info.split('\t').next().unwrap().to_owned();

        let decoders = parse_decoders("av1_8,hevc_8,av1,hevc444,hevc").unwrap();
        let (stream_tx, stream_rx) = mpsc::channel();
        let client = Client::connect(
            Options {
                host: addr,
                state: dir.path().join("client"),
                name: "ffi-wan-client".into(),
                pair: true,
                display: Display {
                    width: 1920,
                    height: 1080,
                    scale: 1.0,
                    refresh: 120,
                    placement: Default::default(),
                    hdr: false,
                    headroom: 0.0,
                },
                decoders,
                input_mode: crate::InputMode::Legacy,
                test_drop_one_in: None,
                test_delay_lost_ms: None,
                cursor: false,
                unlock: None,
                attach_only: false,
                wan_relay: None, expect_fingerprint: None,
            },
            ClientWatcher(stream_tx),
        )
        .unwrap();

        let stream_info = stream_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(stream_info.mode.depth, 8, "rm_accept depth=8 must propagate to StreamInfo");
        assert_eq!(
            state.seen_decoders.lock().unwrap().as_deref(),
            Some("av1_8,hevc_8,av1,hevc444,hevc")
        );

        client.send_message(Message::Configure {
            display: None,
            bitrate: None,
            decoders: None,
            adapt: None,
            gaming: Some(true),
        });
        client.send_message(Message::Configure {
            display: None,
            bitrate: None,
            decoders: None,
            adapt: None,
            gaming: Some(false),
        });
        assert!(client.send_vsync_phase(424_242, 8_333, 1_200));

        // Send a frame from the host so transport RTT samples populate promptly.
        let frame_data = [0x11u8; 64];
        let now_us = unsafe { rm_host_now_us(host) };
        assert_eq!(
            unsafe { rm_host_send_frame(host, frame_data.as_ptr(), frame_data.len(), 1, now_us) },
            1
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let g_ok = *state.gaming.lock().unwrap() == [1, 0];
            let v_ok = state.vsync.lock().unwrap().contains(&(424_242, 8_333, 1_200));
            let r_ok = state.rtt_us.lock().unwrap().iter().any(|&us| us > 0);
            if g_ok && v_ok && r_ok {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        assert_eq!(*state.gaming.lock().unwrap(), [1, 0]);
        assert!(state.vsync.lock().unwrap().contains(&(424_242, 8_333, 1_200)));
        assert!(
            state.rtt_us.lock().unwrap().iter().any(|&us| us > 0),
            "expected on_rtt_us > 0 callback"
        );

        // Clearing callbacks with nulls succeeds cleanly before teardown.
        unsafe {
            rm_host_set_wan_callbacks(host, None, None, None, std::ptr::null_mut());
        }
        client.close();
        unsafe { rm_host_stop(host) };
    }
}
