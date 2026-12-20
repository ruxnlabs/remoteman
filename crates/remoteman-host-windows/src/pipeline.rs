//! The picture path: the driver's shared texture → one Direct3D conversion → the encoder → the
//! client. One thread does all of it, because the device's context is one thread's at a time
//! and the encoder works on the same device. Sending waits while the network is behind, and
//! while it waits the driver goes on replacing the frame in its channel with newer ones: frames
//! are skipped before encoding, never after (every frame refers to the one before).
//!
//! No frame, no send: a still desktop costs nothing. The last converted picture is kept in the
//! encoder's input, so a keyframe or a recovery frame can be made from it when a client asks
//! and nothing on the desktop has changed.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use remoteman_core::host::{Accept, Link};
use remoteman_core::media::VsyncDatagram;
use remoteman_core::pacer::{LAN_RTT_THRESHOLD_US, wan_frame_spread_us};
use remoteman_core::{Codec, Message, Mode};
use remoteman_encode::{FrameEncoder, WanEncodeTuning};
use remoteman_encode::recovery::{Recovery, Sent, WAN_RTT_THRESHOLD_US};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_FAILED};
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

use windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView;

use crate::capture::{Gpu, Source, Take};
use crate::convert::{self, Converter, Output};
use crate::display;
use crate::mirror::Duplication;
use crate::encode;
use crate::vdd::{Driver, Metadata};

pub struct Settings {
    pub driver: Arc<Driver>,
    /// Stream this screen of the PC (Windows' name for it, `\.\DISPLAY1`) as it is, through
    /// Desktop Duplication, instead of the driver's monitor.
    pub duplicate: Option<String>,
    /// A named Only display that may be read back if IddCx publishes no channel.
    pub only_output: Option<String>,
    /// The driver's number for the monitor to stream.
    pub monitor: u32,
    /// The modes the client decodes and this host encodes, the client's favourite first. The
    /// first one this GPU's encoder opens for is used.
    pub modes: Vec<Mode>,
    /// The rate the stream is capped at: the device's.
    pub fps: u32,
    /// The rate the monitor shows frames at: `fps`, or a multiple of it (`session::FAST_DISPLAY`).
    pub source_fps: u32,
    pub bitrate: u32,
    /// Where on the desktop to draw a dot for a moment, to make Windows show a frame when the
    /// channel has none yet.
    pub nudge_at: (i32, i32),
    /// The size the monitor was just brought to, if it was: the channel of that size is the one
    /// to wait for, since for a moment after a mode change the driver still has the old one.
    pub expect: Option<(u32, u32)>,
    /// Send nothing until [`Pipeline::release`]: for a picture that replaces another, which the
    /// client must be told of before its first frame.
    pub held: bool,
    /// Tell the client what the picture is encoded at (the first picture's business only).
    pub status: bool,
    /// The client asked for HDR: BT.2020 PQ if the encoder can say so.
    pub hdr: bool,
    /// Draw the pointer into the picture, as the cursor's thread says it is (for a client that
    /// doesn't draw it, and for a second display).
    pub pointer: Option<Arc<crate::cursor::Drawn>>,
    /// SDR white on the monitor, in nits (Windows' "SDR content brightness"): where an SDR
    /// desktop's white goes in an HDR picture, and what an HDR desktop's SDR white is.
    pub sdr_white: f32,
    /// Interactive gaming hint active when this picture starts.
    pub gaming: bool,
    /// Smoothed link RTT in microseconds when this picture starts (0 until measured).
    pub rtt_us: u64,
    /// Latest client display Vsync phase when this picture starts, if any.
    pub vsync_phase: Option<VsyncDatagram>,
    /// Called when the picture's size changes under a running stream (someone changed the
    /// monitor's mode), after the client has been told.
    pub resized: Box<dyn Fn(u32, u32) + Send>,
}

/// What the picture turned out to be.
#[derive(Debug, Clone, Copy)]
pub struct Started {
    pub fps: u32,
    pub desktop_copy: bool,
    pub mode: Mode,
    pub width: u32,
    pub height: u32,
    /// BT.2020 PQ: SDR white and the monitor's peak, in nits. `None`: BT.709.
    pub hdr: Option<(u32, u32)>,
}

impl Started {
    /// What the client is told of this picture.
    pub fn accept(&self) -> Accept {
        let (colour, (sdr_white, peak)) = match self.hdr {
            Some(light) => ("bt2020-pq", light),
            None => ("bt709", (0, 0)),
        };
        Accept { mode: self.mode, width: self.width, height: self.height, refresh: self.fps, colour: colour.into(), sdr_white, peak }
    }
}

/// An event the picture's thread waits on beside the driver's.
struct Wake(HANDLE);
// SAFETY: an event handle; setting it is allowed from any thread.
unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}
impl Drop for Wake {
    fn drop(&mut self) {
        // SAFETY: ours, and not used again.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Lock-free single-writer / single-reader seqlock carrying the latest `VsyncDatagram`.
#[derive(Default)]
struct AtomicVsync {
    seq: AtomicU64,
    next_vsync_host_us: AtomicU64,
    period_and_margin: AtomicU64,
}

impl AtomicVsync {
    fn store(&self, v: VsyncDatagram) {
        if v.period_us == 0 {
            return;
        }
        let pm = (v.period_us as u64) | ((v.margin_us as u64) << 32);
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.next_vsync_host_us.store(v.next_vsync_host_us, Ordering::Release);
        self.period_and_margin.store(pm, Ordering::Release);
        self.seq.fetch_add(1, Ordering::Release);
    }

    fn load(&self) -> Option<(u64, VsyncDatagram)> {
        for _ in 0..4 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 == 0 {
                return None;
            }
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let next_vsync_host_us = self.next_vsync_host_us.load(Ordering::Acquire);
            let pm = self.period_and_margin.load(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Acquire);
            if s1 == s2 {
                let period_us = pm as u32;
                let margin_us = (pm >> 32) as u32;
                return (period_us > 0).then_some((s1, VsyncDatagram { next_vsync_host_us, period_us, margin_us }));
            }
        }
        None
    }
}

struct Control {
    stop: AtomicBool,
    held: AtomicBool,
    keyframe: AtomicBool,
    /// A loss report not yet acted on: the first frame the client missed, and the newest it
    /// had seen when it said so.
    lost: Mutex<Option<(u32, u32)>>,
    /// The bitrate wanted, in bits a second; the encoder follows it at its next turn.
    bitrate: AtomicU32,
    /// Interactive gaming hint from the client (`Message::Configure { gaming }`).
    gaming: AtomicBool,
    /// Latest smoothed link RTT in microseconds from the core.
    rtt_us: AtomicU64,
    /// Latest client display Vsync phase (`VsyncDatagram`).
    vsync: AtomicVsync,
    wake: Wake,
    check_channel: AtomicBool,
    stream: Mutex<StreamProgress>,
    changed: Condvar,
}

#[derive(Default)]
struct StreamProgress {
    epoch: u64,
    key_size: Option<(u32, u32)>,
    stopped: bool,
}

impl StreamProgress {
    fn restarted(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.key_size = None;
    }

    fn confirms(&self, previous: u64, size: (u32, u32)) -> bool {
        !self.stopped && self.epoch != previous && self.key_size == Some(size)
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    #[test]
    fn resize_closes_the_encoder_before_its_texture_and_the_next_session() {
        use std::cell::RefCell;

        struct Resource<'a>(&'a RefCell<Vec<&'static str>>, &'static str);
        impl Drop for Resource<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push(self.1);
            }
        }

        let events = RefCell::new(Vec::new());
        let old = EncoderInput::new(Resource(&events, "encoder"), Resource(&events, "texture"));
        let result = old.rebuild(|| {
            events.borrow_mut().push("open");
            Err::<(), _>("open failed")
        });
        assert_eq!(events.into_inner(), ["encoder", "texture", "open"]);
        assert_eq!(result, Err("open failed"));
    }

    #[test]
    fn reopen_encoder_drops_old_encoder_before_opening_replacement_on_same_texture() {
        use std::cell::RefCell;

        struct Resource<'a>(&'a RefCell<Vec<&'static str>>, &'static str);
        impl Drop for Resource<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push(self.1);
            }
        }

        let events = RefCell::new(Vec::new());
        let mut input = EncoderInput::new(Resource(&events, "old_encoder"), Resource(&events, "texture"));

        // Reopen succeeds on the same converter texture after dropping old_encoder first.
        let backend = input
            .replace_encoder(|conv| {
                assert_eq!(conv.1, "texture");
                events.borrow_mut().push("open_replacement");
                Ok((Resource(&events, "new_encoder"), encode::Backend::D3D12))
            })
            .unwrap();
        assert_eq!(backend, encode::Backend::D3D12);
        assert_eq!(events.borrow().as_slice(), ["old_encoder", "open_replacement"]);
        assert!(input.encoder().is_ok());

        // Failed reopen drops new_encoder before trying, leaves encoder empty cleanly (no panic).
        let err = input.replace_encoder(|conv| {
            assert_eq!(conv.1, "texture");
            events.borrow_mut().push("open_failed");
            Err::<(Resource<'_>, encode::Backend), _>(anyhow::anyhow!("boom"))
        });
        assert!(err.is_err());
        assert!(input.encoder().is_err());
        assert_eq!(events.borrow().as_slice(), ["old_encoder", "open_replacement", "new_encoder", "open_failed"]);

        // Fallback reopen on the still-alive converter texture restores an active encoder.
        let restored = input
            .replace_encoder(|conv| {
                assert_eq!(conv.1, "texture");
                events.borrow_mut().push("open_fallback");
                Ok((Resource(&events, "fallback_encoder"), encode::Backend::Mf))
            })
            .unwrap();
        assert_eq!(restored, encode::Backend::Mf);
        assert!(input.encoder().is_ok());

        // Dropping EncoderInput drops fallback_encoder before texture.
        drop(input);
        assert_eq!(
            events.into_inner(),
            ["old_encoder", "open_replacement", "new_encoder", "open_failed", "open_fallback", "fallback_encoder", "texture"]
        );
    }

    #[test]
    fn resize_needs_a_keyframe_at_the_requested_size_in_a_later_stream() {
        let wanted = (1920, 1080);
        let mut stream = StreamProgress { key_size: Some(wanted), ..Default::default() };
        let before = stream.epoch;
        assert!(!stream.confirms(before, wanted));
        stream.restarted();
        assert!(!stream.confirms(before, wanted));
        stream.key_size = Some((1280, 720));
        assert!(!stream.confirms(before, wanted));
        stream.restarted();
        stream.key_size = Some(wanted);
        assert!(stream.confirms(before, wanted));
        assert!(!stream.confirms(stream.epoch, wanted));
        stream.stopped = true;
        assert!(!stream.confirms(before, wanted));
    }
}

impl Control {
    fn wake(&self) {
        // SAFETY: a live event.
        let _ = unsafe { SetEvent(self.wake.0) };
    }
}

pub struct Pipeline {
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

impl Pipeline {
    /// Start streaming the driver's monitor to `link`. Returns once the first picture's size
    /// and mode are known (or it is clear there will be none).
    pub fn start(mut settings: Settings, link: Link) -> Result<(Self, Started)> {
        // SAFETY: an unnamed event that resets itself.
        let wake = Wake(unsafe { CreateEventW(None, false, false, None) }.context("CreateEvent")?);
        let vsync = AtomicVsync::default();
        if let Some(phase) = settings.vsync_phase {
            vsync.store(phase);
        }
        let control = Arc::new(Control {
            stop: AtomicBool::new(false),
            held: AtomicBool::new(settings.held),
            keyframe: AtomicBool::new(true),
            lost: Mutex::new(None),
            bitrate: AtomicU32::new(settings.bitrate),
            gaming: AtomicBool::new(settings.gaming),
            rtt_us: AtomicU64::new(settings.rtt_us),
            vsync,
            wake,
            check_channel: AtomicBool::new(false),
            stream: Mutex::default(),
            changed: Condvar::new(),
        });
        let (ready_tx, ready_rx) = mpsc::channel::<Result<Started>>();
        if let Some(drawn) = &settings.pointer {
            let c = control.clone();
            drawn.set_wake(Box::new(move || c.wake()));
        }
        let c = control.clone();
        let thread = std::thread::Builder::new().name("picture".into()).spawn(move || {
            let _mmcss = crate::priority::boost_current_thread(Some("Games"));
            let picture = match Picture::open(&mut settings) {
                Ok(p) => {
                    let _ = ready_tx.send(Ok(Started { fps: settings.fps, desktop_copy: matches!(p.source, Frames::Desktop(_)), mode: p.mode, width: p.width, height: p.height, hdr: p.hdr }));
                    p
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            if let Err(e) = run(picture, &settings, &link, &c) {
                tracing::error!("the picture stopped: {e:#}");
            }
            c.stream.lock().unwrap().stopped = true;
            c.changed.notify_all();
        })?;
        let started = ready_rx.recv().context("the picture's thread died")??;
        Ok((Self { control, thread: Some(thread) }, started))
    }

    /// Ask the picture thread to pick up the changed channel promptly. Windows accepting
    /// the mode alone doesn't prove the encoder can produce a picture at that size.
    pub fn follow_resize(&self, change: impl FnOnce() -> Result<Option<display::Area>>) -> Result<Option<display::Area>> {
        let c = &self.control;
        // Snapshot before changing the mode: the worker can reopen and send its first frame
        // before the Windows display call returns.
        let previous = c.stream.lock().unwrap().epoch;
        let Some(at) = change()? else { return Ok(None) };
        let size = (at.width, at.height);
        c.check_channel.store(true, Ordering::Relaxed);
        c.wake();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut progress = c.stream.lock().unwrap();
        while !progress.stopped && !progress.confirms(previous, size) && Instant::now() < deadline {
            drop(progress);
            // The driver publishes its channel at the next draw after being asked. The
            // first draw can still land on the old channel while Windows switches.
            display::nudge((at.left, at.top));
            let wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(300));
            (progress, _) = c.changed.wait_timeout_while(c.stream.lock().unwrap(), wait, |p| !p.stopped && !p.confirms(previous, size)).unwrap();
        }
        c.check_channel.store(false, Ordering::Relaxed);
        ensure!(!progress.stopped, "the picture thread stopped during the resize");
        ensure!(progress.confirms(previous, size), "no keyframe at {size:?} in a new stream");
        Ok(Some(at))
    }

    /// Let a pipeline that was started held back send.
    pub fn release(&self) {
        self.control.held.store(false, Ordering::Relaxed);
        self.control.wake();
    }

    /// Make the next frame a keyframe.
    pub fn request_keyframe(&self) {
        self.control.keyframe.store(true, Ordering::Relaxed);
        self.control.wake();
    }

    /// Encode at this many bits a second from now on.
    pub fn set_bitrate(&self, bitrate: u32) {
        self.control.bitrate.store(bitrate, Ordering::Relaxed);
        self.control.wake();
    }

    /// Update the interactive gaming hint lock-free.
    pub fn set_gaming(&self, on: bool) {
        if self.control.gaming.swap(on, Ordering::Relaxed) != on {
            self.control.wake();
        }
    }

    /// Update the measured link RTT in microseconds lock-free.
    pub fn set_rtt_us(&self, rtt_us: u64) {
        let prev = self.control.rtt_us.swap(rtt_us, Ordering::Relaxed);
        let was_wan = prev >= 8_000;
        let now_wan = rtt_us >= 8_000;
        if was_wan != now_wan {
            self.control.wake();
        }
    }

    /// Update client display Vsync-phase feedback lock-free.
    pub fn set_vsync_phase(&self, phase: VsyncDatagram) {
        self.control.vsync.store(phase);
    }

    /// The client missed frames from `first` on, and had seen up to `last` when it said so:
    /// recover at the next frame.
    pub fn report_lost(&self, first: u32, last: u32) {
        {
            // Of reports not yet acted on, keep the earliest loss and the newest sighting.
            let mut lost = self.control.lost.lock().unwrap();
            *lost = Some(lost.map_or((first, last), |(f, l)| (f.min(first), l.max(last))));
        }
        self.control.wake();
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
        self.control.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Where the frames come from: the driver's channel, or one of the PC's screens.
enum Frames {
    Driver(Source),
    Screen(Duplication),
    Desktop(crate::desktop_copy::DesktopCopy),
}

impl Frames {
    fn meta(&self) -> Metadata {
        match self {
            Frames::Driver(s) => s.meta,
            Frames::Screen(d) => d.meta,
            Frames::Desktop(d) => d.meta,
        }
    }

    fn take<R>(&mut self, gpu: &Gpu, again: bool, read: impl FnOnce(&ID3D11ShaderResourceView, &Metadata) -> R) -> Result<Take<R>> {
        match self {
            Frames::Driver(s) => s.take(gpu, again, read),
            // (Waits for the desktop to change, a few milliseconds at most, so that the
            // thread's other business is seen to soon.)
            Frames::Screen(d) => d.take(gpu, again, Duration::from_millis(8), read),
            Frames::Desktop(d) => d.take(gpu, again, read),
        }
    }

    /// The driver's counts, or the frames taken of a screen.
    fn counts(&self) -> Option<(u64, u64, u64, u64)> {
        match self {
            Frames::Driver(s) => s.counts(),
            Frames::Screen(d) => Some((d.frames(), 0, 0, 0)),
            Frames::Desktop(d) => Some((d.meta.frame_counter, 0, 0, 0)),
        }
    }
}

/// An encoder owns a registration of the converter's output texture. Release the
/// registration before the texture, and close the session before opening its replacement.
struct EncoderInput<E, C> {
    encoder: Option<E>,
    converter: C,
}

impl<E, C> EncoderInput<E, C> {
    fn new(encoder: E, converter: C) -> Self {
        Self { encoder: Some(encoder), converter }
    }

    fn encoder(&self) -> Result<&E> {
        self.encoder.as_ref().context("no active encoder")
    }

    fn encoder_mut(&mut self) -> Result<&mut E> {
        self.encoder.as_mut().context("no active encoder")
    }

    fn rebuild<R>(self, open: impl FnOnce() -> R) -> R {
        drop(self);
        open()
    }

    /// Drop the active encoder BEFORE opening its replacement on the same converter texture so
    /// the texture is never registered twice and concurrent-session limits are not exceeded.
    fn replace_encoder<R>(&mut self, open: impl FnOnce(&C) -> Result<(E, R)>) -> Result<R> {
        drop(self.encoder.take());
        let (encoder, meta) = open(&self.converter)?;
        self.encoder = Some(encoder);
        Ok(meta)
    }
}

enum ReopenError {
    /// Opening at the requested settings failed, and the previous encoder settings were restored
    /// (caller must request an IDR keyframe for the fresh session).
    Recovered(anyhow::Error),
    /// Both the requested reopen and restoring the previous encoder failed; no encoder is open.
    Fatal(anyhow::Error),
}

/// Everything one picture is made with. In this order because they are dropped in it: the
/// encoder before the texture it reads, and all of them before the device.
struct Picture {
    encoding: EncoderInput<Box<dyn FrameEncoder>, Converter>,
    recovery: Recovery,
    source: Frames,
    gpu: Gpu,
    mode: Mode,
    width: u32,
    height: u32,
    /// BT.2020 PQ (SDR white and peak, in nits), or BT.709.
    hdr: Option<(u32, u32)>,
    /// True when the active encoder backend is NVENC (supports live tuning and WAN reopen).
    is_nvenc: bool,
    /// Bitrate and WAN context with which the currently active encoder was opened (for fallback).
    opened_bitrate: u32,
    opened_wan: encode::WanContext,
    /// Active WAN/gaming tuning applied to the open encoder.
    tuning: WanEncodeTuning,
    /// Whether the encoder was opened with WAN DPB sizing.
    wan_dpb: bool,
    /// The encoder's input holds a picture: there is something to encode again.
    have: bool,
    /// Take the newest frame even if it was taken before (a new client, or a new channel).
    again: bool,
}

/// The driver's frame channel, waiting for it if it isn't there yet: the driver makes it at
/// the first frame after it was first asked about, so the desktop is made to draw something.
fn wait_for_channel(s: &Settings, patience: Duration) -> Result<Option<crate::vdd::Channel>> {
    let began = Instant::now();
    let mut tries = 0u32;
    loop {
        if let Some(channel) = display::channel(&s.driver, s.monitor)? {
            let size = channel.snapshot().map(|m| (m.width, m.height));
            // Not the size the monitor is in now: the channel of the swap chain Windows is
            // about to take away. Give the new one three seconds, then take what there is.
            if s.expect.is_none() || size == s.expect || began.elapsed() > Duration::from_secs(3) {
                if s.expect.is_some() && size != s.expect {
                    tracing::warn!(after_ms = began.elapsed().as_millis() as u64, ?size, expected = ?s.expect, "the frame channel isn't the monitor's size: Windows may be scaling the desktop onto another mode");
                } else if tries > 0 {
                    tracing::info!(after_ms = began.elapsed().as_millis() as u64, tries, ?size, "the frame channel is there");
                }
                return Ok(Some(channel));
            }
        }
        if tries == 0 {
            tracing::info!(monitor = s.monitor, expected = ?s.expect, origin = ?s.nudge_at, "the driver has no frame channel yet (it makes one at the next frame Windows shows); making the desktop draw");
        }
        if began.elapsed() >= patience {
            return Ok(None);
        }
        tries += 1;
        display::nudge(s.nudge_at);
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct BuiltEncoder {
    encoding: EncoderInput<Box<dyn FrameEncoder>, Converter>,
    mode: Mode,
    hdr: Option<(u32, u32)>,
    is_nvenc: bool,
    tuning: WanEncodeTuning,
    wan_dpb: bool,
}

fn new_recovery(encoder: &dyn FrameEncoder, fps: u32, wan: encode::WanContext) -> Recovery {
    let mut recovery = Recovery::new(encoder.short_term(), encoder.long_term(), fps);
    recovery.set_rtt_us(wan.rtt_us);
    recovery.set_wan_mode(wan.gaming);
    recovery
}

/// A converter and an encoder for the picture `meta` describes, in the first of `modes` the
/// encoder opens for, and HDR if asked and the encoder can say so.
fn build(gpu: &Gpu, meta: &Metadata, s: &Settings, modes: &[Mode], bitrate: u32, wan: encode::WanContext) -> Result<BuiltEncoder> {
    let (width, height) = (meta.width, meta.height);
    ensure!(width % 2 == 0 && height % 2 == 0 && width >= 64 && height >= 64, "the monitor is {width}x{height}; sizes must be even and at least 64");
    let (input, note) = convert::input_for(meta.format, meta.is_hdr != 0, s.sdr_white)?;
    if let Some(note) = note {
        tracing::warn!("{note}");
    }
    let has_10bit = modes.iter().any(|m| m.depth == 10);
    let hdr = s.hdr && encode::can_hdr(gpu) && has_10bit;
    if s.hdr && !hdr {
        if !has_10bit {
            tracing::warn!("the client asked for HDR, which requires 10-bit, but offered no 10-bit decoder: the picture is SDR");
        } else {
            tracing::warn!("the client asked for HDR, which this GPU's encoder isn't told how to say: the picture is SDR");
        }
    }
    let output = if hdr { Output::Pq { sdr_white: s.sdr_white } } else { Output::Sdr };
    // The monitor's peak as Windows was told it (its EDID's), else PQ's usual 1000.
    let light = hdr.then(|| (s.sdr_white.round() as u32, if meta.max_nits > 0.0 { meta.max_nits.round() as u32 } else { 1000 }));
    let light_sei = hdr.then(|| encode::hdr_light(meta, s.sdr_white));
    // AV1 gets no metadata OBUs: on 2026-11-20 the iPad's VideoToolbox AV1 decoder gave no picture,
    // and no error, for samples holding them (the Mac's took them), so an iPad app that passes
    // them on stays black. Devices have the light levels from the stream message anyway.
    // REMOTEMAN_AV1_HDR_METADATA=1 sends them.
    let av1_light = std::env::var("REMOTEMAN_AV1_HDR_METADATA").as_deref() == Ok("1");
    let wan_dpb = wan.gaming || wan.rtt_us >= WAN_RTT_THRESHOLD_US;
    let mut refused = Vec::new();
    for (mode, backend) in encode::plan_for(gpu, hdr, modes) {
        let target = convert::TargetFormat::for_mode(mode, hdr);
        let converter = match Converter::new_with_format(gpu, width, height, input, output, target) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(?mode, ?target, ?backend, "{e:#}");
                refused.push(format!("{mode:?} converter ({target:?}): {e:#}"));
                continue;
            }
        };
        let tuning = encode::tuning_for(mode, width, height, s.fps, bitrate, wan);
        match encode::open_backend_with_wan(gpu, &converter.output, &encode::Settings { mode, width, height, fps: s.fps, bitrate, hdr, light: if mode.codec == Codec::Av1 && !av1_light { None } else { light_sei } }, backend, wan) {
            Ok(encoder) => {
                tracing::info!(?mode, ?target, width, height, fps = s.fps, bitrate, gaming = wan.gaming, rtt_us = wan.rtt_us, rate_buffer_fps = remoteman_encode::RATE_BUFFER_FPS.load(Ordering::Relaxed), format = meta.format, hdr = meta.is_hdr, ?input, ?output, "encoder ready ({})", encoder.note());
                return Ok(BuiltEncoder {
                    encoding: EncoderInput::new(encoder, converter),
                    mode,
                    hdr: light,
                    is_nvenc: backend == encode::Backend::Nvenc,
                    tuning,
                    wan_dpb,
                });
            }
            Err(e) => {
                tracing::warn!(?mode, ?backend, "{e:#}");
                refused.push(format!("{mode:?} ({backend:?}): {e:#}"));
            }
        }
    }
    if refused.is_empty() {
        bail!("no encoder supports {modes:?} (hdr={hdr}) on {}", gpu.adapter);
    }
    bail!("no encoder opened: {}", refused.join("; "))
}

impl Picture {
    fn open(s: &mut Settings) -> Result<Self> {
        let wan = encode::WanContext { gaming: s.gaming, rtt_us: s.rtt_us };
        if let Some(device) = &s.duplicate {
            let gpu = Gpu::on_adapter(crate::mirror::adapter_of(device)?)?;
            let screen = Duplication::open(&gpu, device)?;
            let meta = screen.meta;
            let built = build(&gpu, &meta, s, &s.modes, s.bitrate, wan)?;
            let recovery = new_recovery(built.encoding.encoder()?.as_ref(), s.fps, wan);
            return Ok(Self { encoding: built.encoding, recovery, gpu, mode: built.mode, width: meta.width, height: meta.height, hdr: built.hdr, is_nvenc: built.is_nvenc, opened_bitrate: s.bitrate, opened_wan: wan, tuning: built.tuning, wan_dpb: built.wan_dpb, source: Frames::Screen(screen), have: false, again: true });
        }
        let Some(channel) = wait_for_channel(s, Duration::from_secs(6))? else {
            let device = s.only_output.as_deref().context("the driver still has no frame channel after 6 seconds")?;
            s.fps = s.fps.min(crate::desktop_copy::MAX_FPS);
            s.hdr = false;
            let mut errors = Vec::new();
            for luid in crate::desktop_copy::adapters()? {
                let attempt = (|| -> Result<Self> {
                    let gpu = Gpu::on_adapter(luid)?;
                    let mut desktop = crate::desktop_copy::DesktopCopy::open(&gpu, device, s.monitor, s.fps)?;
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !matches!(desktop.take(&gpu, true, |_, _| ())?, Take::Frame(())) {
                        ensure!(Instant::now() < deadline, "could not read the confirmed desktop on {device}");
                    }
                    let meta = desktop.meta;
                    let built = build(&gpu, &meta, s, &s.modes, s.bitrate, wan)?;
                    let recovery = new_recovery(built.encoding.encoder()?.as_ref(), s.fps, wan);
                    tracing::warn!(device, width = meta.width, height = meta.height, fps = s.fps, "no IddCx frame channel after 6 seconds; capturing the Only desktop through GDI");
                    Ok(Self { encoding: built.encoding, recovery, gpu, mode: built.mode, width: meta.width, height: meta.height, hdr: built.hdr, is_nvenc: built.is_nvenc, opened_bitrate: s.bitrate, opened_wan: wan, tuning: built.tuning, wan_dpb: built.wan_dpb, source: Frames::Desktop(desktop), have: false, again: true })
                })();
                match attempt {
                    Ok(picture) => return Ok(picture),
                    Err(e) => errors.push(format!("{luid:?}: {e:#}")),
                }
            }
            bail!("no driver frame channel or usable desktop capture on {device}: {}", errors.join(", "));
        };
        let meta = channel.snapshot().context("the frame channel's metadata isn't readable (never whole, or not this driver's)")?;
        tracing::info!(
            width = meta.width,
            height = meta.height,
            format = meta.format,
            hdr = meta.is_hdr,
            slots = channel.slots.len(),
            frames = meta.frame_counter,
            generation = meta.generation(),
            flags = format!("{:#x}", channel.flags),
            "frame channel"
        );
        let gpu = Gpu::on_adapter((meta.luid_low, meta.luid_high))?;
        let source = Source::open(&gpu, channel)?;
        let built = build(&gpu, &source.meta, s, &s.modes, s.bitrate, wan)?;
        let recovery = new_recovery(built.encoding.encoder()?.as_ref(), s.fps, wan);
        Ok(Self { encoding: built.encoding, recovery, gpu, mode: built.mode, width: source.meta.width, height: source.meta.height, hdr: built.hdr, is_nvenc: built.is_nvenc, opened_bitrate: s.bitrate, opened_wan: wan, tuning: built.tuning, wan_dpb: built.wan_dpb, source: Frames::Driver(source), have: false, again: true })
    }

    /// The channel in hand is dead (or may be): take the driver's current one. If the picture
    /// is another size or format now, the stream starts afresh as that. False: the driver has
    /// no channel at the moment (between two modes); try again later.
    fn reopen(mut self, s: &Settings, link: &Link, control: &Control, bitrate: u32, wan: encode::WanContext, current: Option<crate::vdd::Channel>) -> Result<(Self, bool)> {
        let mut next_gpu = None;
        let source = match &s.duplicate {
            Some(device) => match Duplication::open(&self.gpu, device) {
                Ok(d) => Frames::Screen(d),
                Err(e) => {
                    tracing::debug!("the screen can't be duplicated yet: {e:#}");
                    return Ok((self, false));
                }
            },
            None if matches!(self.source, Frames::Desktop(_)) => {
                let device = s.only_output.as_deref().context("no Only display for desktop capture")?;
                match crate::desktop_copy::DesktopCopy::open(&self.gpu, device, s.monitor, s.fps) {
                    Ok(d) => Frames::Desktop(d),
                    Err(_) => return Ok((self, false)),
                }
            }
            None => {
                let current = match current {
                    Some(channel) => Some(channel),
                    None => display::channel(&s.driver, s.monitor)?,
                };
                let Some(channel) = current else { return Ok((self, false)) };
                let meta = channel.snapshot().context("the replacement frame channel's metadata isn't readable")?;
                let luid = (meta.luid_low, meta.luid_high);
                if luid != self.gpu.luid {
                    next_gpu = Some(Gpu::on_adapter(luid)?);
                }
                Frames::Driver(Source::open(next_gpu.as_ref().unwrap_or(&self.gpu), channel)?)
            }
        };
        let (old, new) = (self.source.meta(), source.meta());
        self.source = source;
        if next_gpu.is_some() || (old.width, old.height, old.format, old.is_hdr) != (new.width, new.height, new.format, new.is_hdr) {
            tracing::info!(from = format!("{}x{}", old.width, old.height), to = format!("{}x{}", new.width, new.height), format = new.format, hdr = new.is_hdr, "the monitor changed; the picture starts afresh");
            // Only this mode: the client has its decoder set up for it.
            let built = self.encoding.rebuild(|| {
                if let Some(gpu) = next_gpu {
                    self.gpu = gpu;
                }
                build(&self.gpu, &new, s, std::slice::from_ref(&self.mode), bitrate, wan)
            })?;
            self.encoding = built.encoding;
            self.recovery = new_recovery(self.encoding.encoder()?.as_ref(), s.fps, wan);
            self.is_nvenc = built.is_nvenc;
            self.opened_bitrate = bitrate;
            self.opened_wan = wan;
            self.tuning = built.tuning;
            self.wan_dpb = built.wan_dpb;
            (self.width, self.height, self.have, self.hdr) = (new.width, new.height, false, built.hdr);
            if !link.restart(Started { fps: s.fps, desktop_copy: matches!(self.source, Frames::Desktop(_)), mode: built.mode, width: new.width, height: new.height, hdr: built.hdr }.accept()) {
                bail!("the client is gone");
            }
            control.stream.lock().unwrap().restarted();
            (s.resized)(new.width, new.height);
        } else {
            tracing::info!("the driver's frame channel was replaced; carrying on with the new one");
        }
        self.again = true;
        Ok((self, true))
    }

    /// Open the encoder again at `bitrate` and `wan` tuning, on the same converter, for the same
    /// picture and mode: for rate changes on encoders that can't change live, or for upgrading
    /// NVENC preset / 2-pass / DPB when entering WAN or gaming mode.
    ///
    /// Drops the active encoder before opening its replacement so the converter's `ID3D11Texture2D`
    /// is never registered twice and concurrent-session limits are not exceeded. Updates
    /// `self.is_nvenc` from the backend that actually opened. If opening at the requested settings
    /// fails, attempts to reopen with the previous working settings so the stream can continue.
    fn reopen_encoder(&mut self, s: &Settings, bitrate: u32, wan: encode::WanContext) -> std::result::Result<(), ReopenError> {
        let meta = self.source.meta();
        let hdr = self.hdr.is_some();
        let av1_light = std::env::var("REMOTEMAN_AV1_HDR_METADATA").as_deref() == Ok("1");
        let light = (hdr && (self.mode.codec != Codec::Av1 || av1_light)).then(|| encode::hdr_light(&meta, s.sdr_white));
        let prev_bitrate = self.opened_bitrate;
        let prev_wan = self.opened_wan;
        let gpu = &self.gpu;
        let mode = self.mode;
        let (width, height, fps) = (self.width, self.height, s.fps);
        let settings = encode::Settings { mode, width, height, fps, bitrate, hdr, light };
        match self.encoding.replace_encoder(|converter| encode::open_with_wan(gpu, &converter.output, &settings, wan)) {
            Ok(backend) => {
                let enc = self.encoding.encoder().map_err(ReopenError::Fatal)?;
                tracing::info!(bitrate, ?backend, gaming = wan.gaming, rtt_us = wan.rtt_us, "encoder opened again ({})", enc.note());
                self.is_nvenc = backend == encode::Backend::Nvenc;
                self.opened_bitrate = bitrate;
                self.opened_wan = wan;
                self.tuning = encode::tuning_for(mode, width, height, fps, bitrate, wan);
                self.wan_dpb = wan.gaming || wan.rtt_us >= WAN_RTT_THRESHOLD_US;
                self.recovery.renewed(enc.short_term(), enc.long_term(), fps);
                self.recovery.set_rtt_us(wan.rtt_us);
                self.recovery.set_wan_mode(wan.gaming);
                Ok(())
            }
            Err(open_err) => {
                if (prev_bitrate, prev_wan) == (bitrate, wan) {
                    return Err(ReopenError::Fatal(open_err));
                }
                let fallback = encode::Settings { mode, width, height, fps, bitrate: prev_bitrate, hdr, light };
                match self.encoding.replace_encoder(|converter| encode::open_with_wan(gpu, &converter.output, &fallback, prev_wan)) {
                    Ok(backend) => {
                        let enc = self.encoding.encoder().map_err(ReopenError::Fatal)?;
                        tracing::info!(bitrate = prev_bitrate, ?backend, gaming = prev_wan.gaming, rtt_us = prev_wan.rtt_us, "restored previous encoder ({})", enc.note());
                        self.is_nvenc = backend == encode::Backend::Nvenc;
                        self.opened_bitrate = prev_bitrate;
                        self.opened_wan = prev_wan;
                        self.tuning = encode::tuning_for(mode, width, height, fps, prev_bitrate, prev_wan);
                        self.wan_dpb = prev_wan.gaming || prev_wan.rtt_us >= WAN_RTT_THRESHOLD_US;
                        self.recovery.renewed(enc.short_term(), enc.long_term(), fps);
                        self.recovery.set_rtt_us(wan.rtt_us);
                        self.recovery.set_wan_mode(wan.gaming);
                        Err(ReopenError::Recovered(open_err))
                    }
                    Err(fallback_err) => {
                        Err(ReopenError::Fatal(open_err.context(format!("fallback encoder reopen also failed: {fallback_err:#}"))))
                    }
                }
            }
        }
    }
}

/// An encoder that can't change its rate live is opened again at the new one, from a keyframe:
/// at once when the rate goes down (the network is short), and on the way back up only once the
/// rate asked for has held this long or grown by half, so that the core's small steps up don't
/// each cost a keyframe and a new encoder.
const REOPEN_UP_AFTER: Duration = Duration::from_secs(3);

/// How long ago Windows meant a frame to be shown, in microseconds; 0 if that is still to come
/// or makes no sense.
fn age_us(meta: &Metadata) -> u64 {
    let mut now = 0i64;
    // SAFETY: a live out-parameter.
    if unsafe { QueryPerformanceCounter(&mut now) }.is_err() || meta.qpc_frequency == 0 || meta.present_qpc == 0 {
        return 0;
    }
    let ticks = (now as u64).saturating_sub(meta.present_qpc);
    let us = ticks.saturating_mul(1_000_000) / meta.qpc_frequency;
    if us > 100_000 { 0 } else { us }
}

/// Static refinement (`--refine`): when the picture has been still this long, it is encoded once
/// more with room for [`REFINE_FACTOR`] times the bits, so text and fine detail stop being as
/// soft as the last frame of motion. The next ordinary frame has the rate back.
pub static REFINE: AtomicBool = AtomicBool::new(true);
const REFINE_AFTER: Duration = Duration::from_millis(400);
const REFINE_FACTOR: u32 = 8;
/// The refining frame's constant quantiser when `--refine-qp` gives one (1 to 51); 0 chooses it
/// by the picture's size ([`refine_qp`]).
pub static REFINE_QP: AtomicU32 = AtomicU32::new(0);
/// The constant quantiser of the refining frame: finer for small pictures, coarser for large ones
/// so the one frame stays within a few megabytes even for a page of dense text (measured on a
/// worst-case 720p text pattern: QP 24 is 450 kB, 28 is 360 kB, 16 is 630 kB). A 1440p monitor,
/// ultrawide (3440x1440, 4.95 megapixels) or 2560x1600, keeps QP 24, about 2.4 MB for that page:
/// at 32, which it had before, the still picture came out softer than the frames before it, and
/// text in full screen went blurry the moment it stopped moving. 4K gets 28, larger 32.
fn refine_qp(width: u32, height: u32) -> u32 {
    let given = REFINE_QP.load(Ordering::Relaxed);
    if given > 0 {
        return given;
    }
    match width as u64 * height as u64 {
        0..=5_300_000 => 24,
        5_300_001..=9_000_000 => 28,
        _ => 32,
    }
}

/// Static CONSTQP refinement is disabled automatically on gaming sessions, WAN links (`rtt_us >= 8 ms`),
/// or bitrates `<= 60 Mbit/s` so a 450 KB–2.4 MB CONSTQP burst never stalls a WAN queue.
pub(crate) fn allow_refine(global_refine: bool, gaming: bool, rtt_us: u64, bitrate: u32) -> bool {
    global_refine && !gaming && rtt_us < 8_000 && bitrate > 60_000_000
}

/// True when the capture source refreshes fast enough above the stream's target FPS (e.g.
/// 240 Hz VDD feeding a 60/120 Hz stream) to select capture phases on a beat without holding
/// or dropping frames drawn at a matching fixed display cadence.
fn is_fast_source(source_fps: u32, fps: u32) -> bool {
    source_fps >= fps.saturating_mul(3) / 2
}

/// How long to sleep before calling `source.take()` / `converter.convert()` so a faster source
/// (e.g. 240 Hz feeding a 60/120 Hz stream) does not run wasted GPU conversions and D3D11 flushes.
/// Always returns `None` when `!use_beat` (matching-rate display) so drawn DWM frames are never
/// held back, and returns `None` once within the capture lead window (~0.5–1 ms before `beat`).
fn pacing_wait(now: Instant, last_sent: Instant, soonest: Duration, beat: Instant, interval: Duration, use_beat: bool) -> Option<Duration> {
    if !use_beat {
        return None;
    }
    let earliest_soonest = last_sent + soonest;
    let beat_lead = Duration::from_millis(1).min(interval.mul_f32(0.1));
    let earliest_beat = beat.checked_sub(beat_lead).unwrap_or(beat);
    earliest_soonest.max(earliest_beat).checked_duration_since(now)
}

/// True when the client's display refresh period matches our stream interval within ±5%.
fn vsync_period_matches(period_us: u32, stream_period_us: u64) -> bool {
    period_us > 0 && stream_period_us > 0 && (period_us as u64).abs_diff(stream_period_us).saturating_mul(20) <= stream_period_us
}

/// Minimum client decode+present headroom applied even for legacy viewers sending smaller margins.
const MIN_VSYNC_MARGIN_US: u64 = 4_500;
/// Maximum client decode+present headroom accepted from a viewer `VsyncDatagram`.
const MAX_VSYNC_MARGIN_US: u64 = 20_000;
/// Upper bound on total capture-to-present lead time (150 ms).
const MAX_VSYNC_LEAD_US: u64 = 150_000;

/// Compute total capture-to-present lead time in microseconds:
/// `encode_us + one_way (rtt_us / 2) + pacer_spread_us + max(margin_us, 4_500)`, clamped `<= 150 ms`.
fn vsync_lead_us(encode_us: u64, rtt_us: u64, pacer_spread_us: u64, margin_us: u32) -> u64 {
    let one_way_us = rtt_us.min(300_000) / 2;
    let decode_margin_us = (margin_us as u64).clamp(MIN_VSYNC_MARGIN_US, MAX_VSYNC_MARGIN_US);
    (encode_us.min(20_000) + one_way_us + pacer_spread_us.min(15_000) + decode_margin_us)
        .min(MAX_VSYNC_LEAD_US)
}

/// Compute a bounded per-frame phase nudge (in microseconds) for `beat` so host capture starts
/// just-in-time for `next_vsync - (encode_us + rtt_us / 2 + pacer_spread_us + max(margin_us, 4_500))`.
/// Returns `None` when `!fast` (matching-rate display whose DWM scanout phase cannot be slewed
/// without adding latency or dropping frames) or when `vsync.period_us` does not match
/// `stream_period_us` within ±5%.
fn compute_vsync_slew_us(
    beat_us: i128,
    vsync: VsyncDatagram,
    stream_period_us: u64,
    encode_us: u64,
    rtt_us: u64,
    pacer_spread_us: u64,
    fast: bool,
) -> Option<i64> {
    if !fast || !vsync_period_matches(vsync.period_us, stream_period_us) {
        return None;
    }
    let p = vsync.period_us as i128;
    let lead_us = vsync_lead_us(encode_us, rtt_us, pacer_spread_us, vsync.margin_us);
    let target_phase = (vsync.next_vsync_host_us as i128) - (lead_us as i128);
    let raw = (target_phase - beat_us).rem_euclid(p);
    let err = if raw > p / 2 { raw - p } else { raw };
    // Ignore sub-250 us jitter so phase stays rock-solid once locked.
    if err.abs() <= 250 {
        return Some(0);
    }
    let max_slew = (vsync.period_us as i64 / 11).clamp(350, 1_500);
    Some(((err / 2) as i64).clamp(-max_slew, max_slew))
}

/// Minimum interval between automatic NVENC tuning reopens driven by RTT/bitrate changes.
const TUNING_REOPEN_COOLDOWN: Duration = Duration::from_secs(5);
/// Stop steering capture phase if no fresh client `VsyncDatagram` has arrived for this long.
const VSYNC_FRESHNESS: Duration = Duration::from_secs(5);

/// A stretch of motion: the frames from the first new picture after a still moment until the
/// picture is still again. Said once it ends, when one of its frames was large, so a window
/// opening shows how coarse its last frame was before the still picture was refined.
#[derive(Default)]
struct Motion {
    began: Option<Instant>,
    last: Option<Instant>,
    frames: u32,
    bytes: u64,
    largest: usize,
    qp_largest: u32,
    qp_max: u32,
    qp_last: u32,
}

/// Still this long before a new picture, and it starts a new stretch of motion.
const MOTION_GAP: Duration = Duration::from_millis(150);
/// A stretch is said when a frame in it was at least this large.
const MOTION_SAID: usize = 16_000;

impl Motion {
    fn add(&mut self, bytes: usize, qp: u32) {
        let now = Instant::now();
        self.began.get_or_insert(now);
        self.last = Some(now);
        self.frames += 1;
        self.bytes += bytes as u64;
        if bytes >= self.largest {
            self.largest = bytes;
            self.qp_largest = qp;
        }
        self.qp_max = self.qp_max.max(qp);
        self.qp_last = qp;
    }

    fn end(&mut self, refined: Option<(usize, u32)>) {
        let m = std::mem::take(self);
        if m.largest < MOTION_SAID {
            return;
        }
        let ms = match (m.began, m.last) {
            (Some(a), Some(b)) => b.duration_since(a).as_millis() as u64,
            _ => 0,
        };
        tracing::info!(
            frames = m.frames,
            ms,
            kilobytes = m.bytes / 1000,
            largest_frame_bytes = m.largest,
            qp_of_largest = m.qp_largest,
            qp_max = m.qp_max,
            qp_last = m.qp_last,
            refined_bytes = refined.map(|r| r.0),
            refined_qp = refined.map(|r| r.1),
            "motion, then still"
        );
    }
}

fn run(mut p: Picture, s: &Settings, link: &Link, control: &Control) -> Result<()> {
    let mut motion = Motion::default();
    let mut rate = s.bitrate;
    let mut gaming = control.gaming.load(Ordering::Relaxed);
    let mut rtt_us = control.rtt_us.load(Ordering::Relaxed);
    let mut last_tuning_reopen = Instant::now() - TUNING_REOPEN_COOLDOWN;
    // The rate last asked for, and since when; how often the encoder was opened again for one.
    let (mut asked, mut reopens) = ((rate, Instant::now()), 0u64);
    let (mut frames, mut keys, mut repeats) = (0u64, 0u64, 0u64);
    // What the encoder made of its rate: bytes in all, the largest frame, and its quantiser
    // summed over the frames it said one for (for the average) and at the last frame.
    let (mut bytes, mut largest, mut qp_sum, mut qp_said, mut qp_last) = (0u64, 0usize, 0u64, 0u64, 0u32);
    let began = Instant::now();
    // How long each new picture took from being taken up (converted) to being encoded, in
    // milliseconds; said every ten seconds and at the end.
    let mut took: Vec<f32> = Vec::new();
    // Its parts, for the same log line: taking the frame (the conversion queued with it) and
    // encoding it to its bitstream; and the driver's frame count when the ten seconds began, so
    // frames Windows drew can be set beside frames encoded.
    let (mut took_take, mut took_encode): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());
    let mut driver_at = p.source.counts().map_or(0, |c| c.0);
    let mut took_all: Vec<f32> = Vec::new();
    let mut said_at = Instant::now();
    let mut taken_at = None::<Instant>;
    // When a frame last came, and when the channel was last checked for having been replaced.
    let (mut quiet_since, mut checked) = (Instant::now(), Instant::now());
    // The stream must begin with a keyframe after it starts afresh.
    let mut afresh = false;
    let mut last_nudge = Instant::now();
    let mut wait_failed = false;
    // No more frames a second than the client was told (a monitor that is mirrored, or that
    // doesn't offer the client's rate, shows more): a frame that comes too soon is held back
    // until its turn, and replaced by a newer one if that comes first. The encoder's rate
    // control counts on the rate it was told.
    let interval = Duration::from_secs_f64(1.0 / s.fps.max(1) as f64);
    let stream_period_us = (1_000_000.0 / s.fps.max(1) as f64).round() as u64;
    // How soon after the last frame sent the next may go. A monitor at the stream's rate can't
    // give frames much faster than that, so the cap is loose (0.6 of a frame time, so jitter
    // never costs a frame); one that runs faster on purpose can, so there it is 0.9.
    let fast = is_fast_source(s.source_fps, s.fps);
    let soonest = interval.mul_f32(if fast { 0.9 } else { 0.6 });
    // With a faster monitor (`fast`), turns are kept on a beat of their own:
    // each a frame time after the one before was due, not after it went, and gently
    // phase-locked to the client's display Vsync when periods match.
    let mut beat = Instant::now();
    let mut last_sent = Instant::now() - interval;
    let mut held_back = None::<u64>;
    let mut paced_wakeup = false;
    let mut encode_ema_us = 4_000u64;
    let mut active_vsync: Option<(u64, VsyncDatagram, Instant)> = control.vsync.load().map(|(seq, v)| (seq, v, Instant::now()));
    let mut told_rate = false;
    // The still picture has had its refining frame (until the next new picture).
    let mut refined = false;
    let mut refines = 0u64;
    // The pointer's last change drawn in (none yet).
    let mut pointer_seen = u64::MAX;
    loop {
        if control.stop.load(Ordering::Relaxed) {
            break;
        }
        if control.held.load(Ordering::Relaxed) {
            let handles = [control.wake.0];
            // SAFETY: live event handle; held back waiting for release or stop.
            let waited = unsafe { WaitForMultipleObjects(&handles, false, 100) };
            if waited == WAIT_FAILED {
                std::thread::sleep(Duration::from_millis(50));
            }
            continue;
        }

        // Poll lock-free WAN/gaming/Vsync updates from the host handler.
        let new_gaming = control.gaming.load(Ordering::Relaxed);
        let new_rtt_us = control.rtt_us.load(Ordering::Relaxed);
        let gaming_changed = new_gaming != gaming;
        let rtt_changed = new_rtt_us != rtt_us;
        if gaming_changed || rtt_changed {
            gaming = new_gaming;
            rtt_us = new_rtt_us;
            p.recovery.set_rtt_us(rtt_us);
            p.recovery.set_wan_mode(gaming);
        }
        if let Some((seq, v)) = control.vsync.load() {
            if active_vsync.is_none_or(|(prev, _, _)| prev != seq) {
                active_vsync = Some((seq, v, Instant::now()));
            }
        }
        let wan = encode::WanContext { gaming, rtt_us };

        // A new bitrate takes effect here, with no keyframe; or, where the encoder can't change
        // it live, by opening the encoder again at it (`REOPEN_UP_AFTER`).
        let want = control.bitrate.load(Ordering::Relaxed);
        if want != asked.0 {
            asked = (want, Instant::now());
        }
        if want != rate {
            match p.encoding.encoder_mut()?.set_bitrate(want) {
                Ok(()) => {
                    tracing::info!(from = rate, to = want, "bitrate");
                    rate = want;
                    if s.status {
                        link.send_message(Message::Status { bitrate: Some(rate), host_us: None });
                    }
                }
                Err(live) if want < rate || asked.1.elapsed() >= REOPEN_UP_AFTER || want as u64 * 2 >= rate as u64 * 3 => match p.reopen_encoder(s, want, wan) {
                    Ok(()) => {
                        tracing::info!(from = rate, to = want, "bitrate (the encoder can't change it live: {live:#}; opened again, from a keyframe)");
                        rate = want;
                        reopens += 1;
                        control.keyframe.store(true, Ordering::Relaxed);
                        if s.status {
                            link.send_message(Message::Status { bitrate: Some(rate), host_us: None });
                        }
                    }
                    Err(ReopenError::Recovered(e)) => {
                        tracing::warn!("couldn't change the bitrate: {live:#}; nor open the encoder again at it: {e:#}; restored previous encoder");
                        rate = p.opened_bitrate;
                        control.bitrate.store(rate, Ordering::Relaxed);
                        asked = (rate, Instant::now());
                        control.keyframe.store(true, Ordering::Relaxed);
                    }
                    Err(ReopenError::Fatal(e)) => {
                        return Err(e.context(format!("couldn't change the bitrate ({live:#}) and couldn't reopen the encoder")));
                    }
                },
                // On the way up: wait until the rate asked for holds still.
                Err(_) => {}
            }
        }

        // Apply WAN/gaming NVENC tuning live where supported, or reopen NVENC in-place when
        // init-time parameters (preset, 2-pass, VUI restriction, DPB LTR count) change.
        let want_tuning = encode::tuning_for(p.mode, p.width, p.height, s.fps, rate, wan);
        let want_wan_dpb = wan.gaming || wan.rtt_us >= WAN_RTT_THRESHOLD_US;
        if want_tuning != p.tuning || (p.is_nvenc && want_wan_dpb != p.wan_dpb) {
            let init_changed = p.is_nvenc
                && (want_tuning.preset != p.tuning.preset
                    || want_tuning.multi_pass != p.tuning.multi_pass
                    || want_tuning.bitstream_restriction_vui != p.tuning.bitstream_restriction_vui
                    || want_tuning.split_mode != p.tuning.split_mode
                    || want_wan_dpb != p.wan_dpb);
            if init_changed && (gaming_changed || last_tuning_reopen.elapsed() >= TUNING_REOPEN_COOLDOWN) {
                match p.reopen_encoder(s, rate, wan) {
                    Ok(()) => {
                        reopens += 1;
                        last_tuning_reopen = Instant::now();
                        control.keyframe.store(true, Ordering::Relaxed);
                    }
                    Err(ReopenError::Recovered(e)) => {
                        tracing::warn!("couldn't reopen encoder for WAN/gaming tuning: {e:#}; restored previous encoder");
                        rate = p.opened_bitrate;
                        last_tuning_reopen = Instant::now();
                        control.keyframe.store(true, Ordering::Relaxed);
                    }
                    Err(ReopenError::Fatal(e)) => {
                        return Err(e.context("couldn't reopen encoder for WAN/gaming tuning"));
                    }
                }
            } else if want_tuning.vbv_fps != p.tuning.vbv_fps
                || want_tuning.first_key_scale != p.tuning.first_key_scale
                || want_tuning.spatial_aq != p.tuning.spatial_aq
                || want_tuning.aq_strength != p.tuning.aq_strength
            {
                if let Err(e) = p.encoding.encoder_mut()?.set_tuning(&want_tuning) {
                    tracing::debug!("live encoder tuning update declined: {e:#}");
                }
                p.tuning.vbv_fps = want_tuning.vbv_fps;
                p.tuning.first_key_scale = want_tuning.first_key_scale;
                p.tuning.spatial_aq = want_tuning.spatial_aq;
                p.tuning.aq_strength = want_tuning.aq_strength;
                p.tuning.allow_refine = want_tuning.allow_refine;
            }
        }

        // The pointer moved or changed: the last frame again, with the pointer where it is now.
        if let Some(drawn) = &s.pointer {
            let now = drawn.now.lock().unwrap();
            if now.serial != pointer_seen {
                pointer_seen = now.serial;
                p.encoding.converter.set_pointer(&p.gpu, &now);
                if p.have {
                    p.again = true;
                }
            }
        }

        let asked_now = control.keyframe.load(Ordering::Relaxed) || control.lost.lock().unwrap().is_some();
        // Beat pacing and Vsync phase-lock apply strictly when the source runs faster than the
        // stream (`fast`). On a matching-rate display (`!fast`), DWM sets the scanout phase;
        // holding or slewing drawn frames adds up to ~15 ms of latency and drops frames when
        // slewing across DWM scanout.
        let use_beat = fast;

        // Check the pacing gate BEFORE calling source.take() / converter.convert(): under 240 Hz
        // capture feeding a 60/120 Hz stream, sleeping on `control.wake` alone until within
        // ~0.5–1 ms of `beat` avoids ~75% wasted GPU color conversions and D3D11 flushes.
        if use_beat && p.have && !p.again && !asked_now {
            if let Some(wait) = pacing_wait(Instant::now(), last_sent, soonest, beat, interval, use_beat) {
                let sleep_ms = ((wait.as_micros() + 500) / 1000) as u32;
                if sleep_ms >= 1 {
                    let handles = [control.wake.0];
                    // SAFETY: live event handle; wakes immediately on stop, keyframe, loss, or pointer.
                    let waited = unsafe { WaitForMultipleObjects(&handles, false, sleep_ms.min(100)) };
                    if waited == WAIT_FAILED {
                        std::thread::sleep(Duration::from_millis(sleep_ms.min(100) as u64));
                    }
                    paced_wakeup = true;
                    continue;
                }
            }
        }

        // Wait for a new frame (or housekeeping timeout) unless we just woke for a due beat,
        // need an immediate repeat/recovery, or have a pending `again` frame.
        if !std::mem::take(&mut paced_wakeup) && !p.again && !asked_now {
            let ready = match &p.source {
                Frames::Driver(source) => Some(source.channel().ready),
                Frames::Screen(_) | Frames::Desktop(_) => None,
            };
            let handles = [control.wake.0, ready.unwrap_or_default()];
            // SAFETY: live events. The timeout is for the housekeeping below.
            let patience = match held_back {
                Some(_) if use_beat => beat.saturating_duration_since(Instant::now()).max(interval.saturating_sub(last_sent.elapsed())).as_millis().clamp(1, 100) as u32,
                Some(_) => interval.saturating_sub(last_sent.elapsed()).as_millis().clamp(1, 100) as u32,
                None => 100,
            };
            // A screen has no event to wait on: asking for its frames waits.
            let patience = if ready.is_none() { 0 } else { patience };
            let waited = unsafe { WaitForMultipleObjects(&handles[..if ready.is_none() { 1 } else { 2 }], false, patience) };
            if waited == WAIT_FAILED {
                // Not to become a loop that eats a core in silence.
                if !std::mem::replace(&mut wait_failed, true) {
                    tracing::warn!("waiting for the driver's frame event failed ({}); looking for frames ten times a second instead. Said once.", windows::core::Error::from_thread());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if control.stop.load(Ordering::Relaxed) {
                break;
            }
            if control.held.load(Ordering::Relaxed) {
                continue;
            }
            // Re-check pointer after waiting so drawn cursor changes apply on this frame.
            if let Some(drawn) = &s.pointer {
                let now = drawn.now.lock().unwrap();
                if now.serial != pointer_seen {
                    pointer_seen = now.serial;
                    p.encoding.converter.set_pointer(&p.gpu, &now);
                    if p.have {
                        p.again = true;
                    }
                }
            }
        }

        let again = std::mem::take(&mut p.again);
        let mut frame_arrived = None::<Instant>;
        let taken = {
            let Picture { source, encoding, gpu, .. } = &mut p;
            source.take(gpu, again, |view, meta| {
                frame_arrived = Some(Instant::now());
                encoding.converter.convert(gpu, view);
                link.now_us().saturating_sub(age_us(meta))
            })?
        };
        let arrived_at = frame_arrived.unwrap_or_else(Instant::now);
        if matches!(taken, Take::Frame(_)) {
            took_take.push(arrived_at.elapsed().as_secs_f32() * 1000.0);
        }
        let stamp = match taken {
            Take::Frame(us) => {
                p.have = true;
                refined = false;
                if quiet_since.elapsed() >= MOTION_GAP {
                    motion.end(None);
                }
                quiet_since = Instant::now();
                taken_at = Some(arrived_at);
                Some(us)
            }
            // Asked for the newest frame whatever its state and didn't get it: the driver
            // is writing into that very texture. Ask again in a moment.
            Take::Nothing if again => {
                p.again = true;
                std::thread::sleep(Duration::from_millis(5));
                None
            }
            Take::Nothing => None,
            Take::Stale => {
                let reopened;
                (p, reopened) = p.reopen(s, link, control, rate, wan, None)?;
                afresh |= reopened;
                checked = Instant::now();
                // A new converter: the pointer goes into it afresh.
                pointer_seen = u64::MAX;
                None
            }
        };
        // Windows gives the monitor a new swap chain on a mode change and at other times of its
        // own choosing, and the driver then makes a new channel without a word in the old one.
        // Check when the desktop goes quiet, and more often during a requested mode change.
        let changing = control.check_channel.load(Ordering::Relaxed) && checked.elapsed() >= Duration::from_millis(100);
        let idle = stamp.is_none() && quiet_since.elapsed() > Duration::from_secs(1) && checked.elapsed() > Duration::from_secs(1);
        if matches!(p.source, Frames::Driver(_)) && (changing || idle) {
            checked = Instant::now();
            match display::channel(&s.driver, s.monitor) {
                Ok(Some(current)) if !matches!(&p.source, Frames::Driver(d) if current.same_as(d.channel())) => {
                    let reopened;
                    (p, reopened) = p.reopen(s, link, control, rate, wan, Some(current))?;
                    afresh |= reopened;
                    pointer_seen = u64::MAX;
                }
                Ok(_) => {}
                Err(e) => tracing::debug!("asking after the frame channel: {e:#}"),
            }
        }
        // A screen that doesn't change gives no first picture (Desktop Duplication shows what
        // changes): make Windows draw something, as is done for the driver's monitor.
        if !p.have && matches!(p.source, Frames::Screen(_)) && last_nudge.elapsed() > Duration::from_millis(700) && quiet_since.elapsed() > Duration::from_millis(300) {
            last_nudge = Instant::now();
            tracing::info!("no first picture of the screen yet; making the desktop draw");
            display::nudge(s.nudge_at);
        }
        if afresh && p.have {
            control.keyframe.store(true, Ordering::Relaxed);
            *control.lost.lock().unwrap() = None;
            afresh = false;
        }
        if !p.have {
            continue;
        }

        // Encode when there is a new picture, or when the client needs an answer (a keyframe,
        // a loss) and the desktop is still: then the last picture is encoded again.
        let asked = control.keyframe.load(Ordering::Relaxed) || control.lost.lock().unwrap().is_some();
        // (Counted from when a frame was taken up, not from when it had been sent: encoding
        // and sending take a few milliseconds that the next frame doesn't wait for.)
        let turn = Instant::now();
        let stamp = match stamp.or(held_back.take()) {
            Some(us) if !asked && (turn.duration_since(last_sent) < soonest || (use_beat && turn + interval.mul_f32(0.1) < beat)) => {
                held_back = Some(us);
                None
            }
            other => other,
        };
        // Still for a moment, nobody asking for anything, no frame waiting its turn: the last
        // picture once more, finer. Disabled automatically in gaming/WAN/constrained-bitrate modes.
        let refine_ok = allow_refine(REFINE.load(Ordering::Relaxed), gaming, rtt_us, rate);
        let refining = stamp.is_none() && !asked && !refined && held_back.is_none() && refine_ok && quiet_since.elapsed() >= REFINE_AFTER && p.encoding.encoder()?.can_refine();
        let capture_us = match stamp {
            Some(us) => us,
            None if asked => {
                repeats += 1;
                link.now_us()
            }
            None if refining => link.now_us(),
            None => continue,
        };
        if refining {
            refined = true;
        }
        let idr = control.keyframe.swap(false, Ordering::Relaxed);
        let reported = control.lost.lock().unwrap().take();
        let (p_mode, p_hdr, p_size) = (p.mode, p.hdr.is_some(), (p.width, p.height));
        let Picture { encoding, recovery, source, .. } = &mut p;
        let encoder = encoding.encoder_mut()?;
        let n = recovery.number();
        let plan = recovery.plan(idr, reported, &mut |t| encoder.invalidate(t).inspect_err(|e| tracing::debug!(t, "invalidate: {e:#}")));
        if reported.is_some() {
            tracing::debug!(?reported, n, ?plan, "loss report");
        }
        let qp = refining.then(|| refine_qp(p_size.0, p_size.1));
        let encode_start_us = link.now_us();
        let made = match qp {
            Some(qp) => encoder.encode_refined(0, n, plan.how, REFINE_FACTOR, qp),
            None => encoder.encode_scaled(0, n, plan.how, plan.vbv_scale),
        };
        let encode_end_us = link.now_us();
        let made = made.context("encode")?;
        if refining {
            refines += 1;
            tracing::info!(bytes = made.data.len(), qp = made.qp, "refined the still picture");
            motion.end(Some((made.data.len(), made.qp)));
        } else {
            motion.add(made.data.len(), made.qp);
        }
        if !refining {
            let enc_us = encode_end_us.saturating_sub(encode_start_us);
            took_encode.push(enc_us as f32 / 1000.0);
        }
        if let Some(at) = taken_at.take() {
            let work_us = (at.elapsed().as_micros() as u64).clamp(500, 15_000);
            encode_ema_us = (encode_ema_us * 7 + work_us) / 8;
            took.push(at.elapsed().as_secs_f32() * 1000.0);
        }
        if said_at.elapsed() >= Duration::from_secs(10) && !took.is_empty() {
            took.sort_by(f32::total_cmp);
            // Median and 99th percentile of a part, emptied for the next ten seconds.
            let part = |v: &mut Vec<f32>| -> String {
                if v.is_empty() {
                    return "-".into();
                }
                v.sort_by(f32::total_cmp);
                let said = format!("{:.2}/{:.2}", v[v.len() / 2], v[v.len() * 99 / 100]);
                v.clear();
                said
            };
            let driver_now = source.counts().map_or(0, |c| c.0);
            tracing::info!(
                pictures = took.len(),
                median_ms = format!("{:.2}", took[took.len() / 2]),
                p99_ms = format!("{:.2}", took[took.len() * 99 / 100]),
                worst_ms = format!("{:.2}", took[took.len() - 1]),
                drawn = driver_now.saturating_sub(driver_at),
                take_ms = part(&mut took_take),
                encode_ms = part(&mut took_encode),
                mode = ?p_mode,
                hdr = p_hdr,
                "convert and encode, in the last ten seconds (take and encode: median/p99; drawn: frames Windows gave the driver)"
            );
            driver_at = driver_now;
            // Keep a bounded window so multi-day sessions do not grow memory unboundedly.
            const MAX_TOOK_ALL: usize = 4096;
            took_all.append(&mut took);
            if took_all.len() > MAX_TOOK_ALL {
                let excess = took_all.len() - MAX_TOOK_ALL;
                took_all.drain(..excess);
            }
            said_at = Instant::now();
        }
        let sent = recovery.made(&plan, made.key, made.marked, made.referred);
        frames += 1;
        keys += made.key as u64;
        bytes += made.data.len() as u64;
        largest = largest.max(made.data.len());
        if made.qp > 0 {
            qp_sum += made.qp as u64;
            qp_said += 1;
        }
        qp_last = made.qp;
        let delivered = link.send_frame_with_timing(
            made.data, sent == Sent::Key, sent == Sent::Recovery, capture_us, Some(encode_start_us..encode_end_us),
        );
        last_sent = turn;
        // The next beat a frame time after this one; a beat long missed starts again from now.
        beat = if turn > beat + interval { turn + interval } else { beat + interval };
        // Gently slew `beat` toward the client's display Vsync phase only when capturing from a
        // faster source (`fast`: e.g. 240 Hz VDD -> 60/120 Hz client) and period matches (±5%).
        if fast
            && let Some((_, vsync, seen_at)) = active_vsync
            && seen_at.elapsed() <= VSYNC_FRESHNESS
        {
            let now_inst = Instant::now();
            let now_us = link.now_us() as i128;
            let beat_us = if beat >= now_inst {
                now_us + beat.duration_since(now_inst).as_micros() as i128
            } else {
                now_us - now_inst.duration_since(beat).as_micros() as i128
            };
            let pacer_spread_us = link.pacer_spread_us().unwrap_or_else(|| {
                if rtt_us >= LAN_RTT_THRESHOLD_US {
                    wan_frame_spread_us(s.fps, true)
                } else {
                    0
                }
            });
            if let Some(slew_us) = compute_vsync_slew_us(beat_us, vsync, stream_period_us, encode_ema_us, rtt_us, pacer_spread_us, fast) {
                if slew_us > 0 {
                    beat += Duration::from_micros(slew_us as u64);
                } else if slew_us < 0 {
                    beat = beat.checked_sub(Duration::from_micros((-slew_us) as u64)).unwrap_or(beat);
                }
            }
        }
        if !delivered {
            break;
        }
        if sent == Sent::Key {
            control.stream.lock().unwrap().key_size = Some(p_size);
            control.changed.notify_all();
        }
        // What the picture is encoded at, said once it has begun (viewers show it) and again
        // whenever it changes.
        if s.status && !std::mem::replace(&mut told_rate, true) {
            link.send_message(Message::Status { bitrate: Some(rate), host_us: None });
        }
    }
    took_all.append(&mut took);
    if !took_all.is_empty() {
        took_all.sort_by(f32::total_cmp);
        tracing::info!(pictures = took_all.len(), median_ms = format!("{:.2}", took_all[took_all.len() / 2]), p99_ms = format!("{:.2}", took_all[took_all.len() * 99 / 100]), mode = ?p.mode, hdr = p.hdr.is_some(), "convert and encode, over the whole picture");
    }
    let driver = p.source.counts();
    tracing::info!(
        frames,
        keyframes = keys,
        encoded_again = repeats,
        opened_again_for_rate = reopens,
        refined = refines,
        seconds = began.elapsed().as_secs(),
        kilobytes = bytes / 1000,
        mbit_per_s = format!("{:.1}", bytes as f64 * 8.0 / 1e6 / began.elapsed().as_secs_f64().max(0.001)),
        target_mbit = format!("{:.1}", rate as f64 / 1e6),
        largest_frame_bytes = largest,
        qp_average = if qp_said > 0 { format!("{:.1}", qp_sum as f64 / qp_said as f64) } else { "not said".to_owned() },
        qp_frames = qp_said,
        qp_last,
        driver_frames = driver.map(|d| d.0),
        driver_replaced_unread = driver.map(|d| d.1),
        driver_dropped_held = driver.map(|d| d.2),
        driver_dropped_failed = driver.map(|d| d.3),
        "picture over (the driver's counts are since its channel was made)"
    );
    let t = &p.recovery.tally;
    if t.reports > 0 {
        tracing::info!(
            reports = t.reports,
            recovered = t.recovered,
            long_term = t.long_term,
            early = t.early,
            too_old = t.too_old,
            refused = t.refused,
            unasked = t.unasked,
            unsure = t.unsure,
            behind = ?t.behind,
            "loss reports: answered from a recent frame, from a long-term frame, came before the last answer could arrive, too old (keyframe), refused by the encoder (keyframe); keyframes the encoder made unasked; long-term answers built from another frame than asked; how many frames behind each report was"
        );
    }
    Ok(())
}

#[cfg(test)]
mod wan_pacing_tests {
    use super::*;

    #[test]
    fn refine_disables_automatically_for_gaming_wan_and_low_bitrate() {
        assert!(allow_refine(true, false, 1_000, 150_000_000));
        assert!(allow_refine(true, false, 7_999, 60_000_001));
        assert!(!allow_refine(false, false, 1_000, 150_000_000));
        assert!(!allow_refine(true, true, 1_000, 150_000_000));
        assert!(!allow_refine(true, false, 8_000, 150_000_000));
        assert!(!allow_refine(true, false, 32_000, 150_000_000));
        assert!(!allow_refine(true, false, 1_000, 60_000_000));
        assert!(!allow_refine(true, false, 1_000, 25_000_000));
    }

    #[test]
    fn atomic_vsync_round_trips_lock_free() {
        let cell = AtomicVsync::default();
        assert!(cell.load().is_none());
        let v1 = VsyncDatagram { next_vsync_host_us: 1_234_567, period_us: 16_667, margin_us: 2_500 };
        cell.store(v1);
        let (seq1, got1) = cell.load().expect("stored");
        assert_eq!(got1, v1);
        let v2 = VsyncDatagram { next_vsync_host_us: 1_251_234, period_us: 16_667, margin_us: 3_000 };
        cell.store(v2);
        let (seq2, got2) = cell.load().expect("updated");
        assert_eq!(got2, v2);
        assert!(seq2 > seq1);
    }

    #[test]
    fn pacing_wait_holds_off_only_for_fast_sources_and_releases_at_beat_window() {
        assert!(!is_fast_source(60, 60));
        assert!(!is_fast_source(120, 120));
        assert!(is_fast_source(90, 60));
        assert!(is_fast_source(240, 60));
        assert!(is_fast_source(240, 120));

        let t0 = Instant::now();
        let interval = Duration::from_micros(16_667);
        let soonest = interval.mul_f32(0.9);
        let beat = t0 + interval;
        // Matching-rate 60 Hz display (`fast == false`): never holds drawn DWM frames in pacing_wait.
        assert!(pacing_wait(t0 + Duration::from_millis(1), t0, interval.mul_f32(0.6), beat, interval, false).is_none());
        // Faster source (`fast == true`, e.g. 240 Hz VDD -> 60 Hz client): waits up to 1 ms before beat.
        let wait = pacing_wait(t0 + Duration::from_millis(1), t0, soonest, beat, interval, true).expect("wait");
        assert!(wait > Duration::from_millis(14) && wait < Duration::from_millis(16));
        // Within 1 ms of beat (and past soonest): due immediately!
        assert!(pacing_wait(beat - Duration::from_micros(500), t0, soonest, beat, interval, true).is_none());
    }

    #[test]
    fn vsync_slew_gates_on_fast_source_and_respects_period_tolerance_deadband_and_bounds() {
        let stream_60 = 16_667u64;
        let v60 = VsyncDatagram { next_vsync_host_us: 100_000, period_us: 16_667, margin_us: 2_000 };
        // Matching-rate 60 Hz display (`fast == false`) must never slew beat even with matching period.
        assert_eq!(compute_vsync_slew_us(94_500, v60, stream_60, 2_500, 2_000, 0, false), None);
        assert_eq!(compute_vsync_slew_us(85_000, v60, stream_60, 2_500, 2_000, 0, false), None);

        // Faster source (e.g. 240 Hz VDD -> 60 Hz client, `fast == true`):
        // Period mismatch (> 5%) -> None.
        let v120 = VsyncDatagram { next_vsync_host_us: 100_000, period_us: 8_333, margin_us: 2_000 };
        assert_eq!(compute_vsync_slew_us(92_000, v120, stream_60, 2_500, 2_000, 0, true), None);

        // Matching 60 Hz period (within 5%), LAN (`pacer_spread_us = 0`), legacy margin 2_000 -> floored to 4_500:
        // lead = 2_500 + 1_000 + 0 + 4_500 = 8_000 -> target phase = 92_000 (mod 16_667).
        // Already within 250 us deadband -> 0 slew.
        assert_eq!(compute_vsync_slew_us(92_100, v60, stream_60, 2_500, 2_000, 0, true), Some(0));
        // 2.5 ms late (beat at 94_500) -> pulls earlier by -1250 us.
        assert_eq!(compute_vsync_slew_us(94_500, v60, stream_60, 2_500, 2_000, 0, true), Some(-1_250));
        // 7 ms early (beat at 85_000) -> nudges later, clamped to +1500 us.
        assert_eq!(compute_vsync_slew_us(85_000, v60, stream_60, 2_500, 2_000, 0, true), Some(1_500));
        // 7 ms late (beat at 99_000) -> pulls earlier, clamped to -1500 us.
        assert_eq!(compute_vsync_slew_us(99_000, v60, stream_60, 2_500, 2_000, 0, true), Some(-1_500));
    }

    #[test]
    fn vsync_slew_compensates_wan_rtt_encode_pacer_and_margin_floor() {
        let stream_60 = 16_667u64;
        // Legacy viewer sending 2_500 us margin gets floored to 4_500 us.
        let v_legacy = VsyncDatagram { next_vsync_host_us: 100_000, period_us: 16_667, margin_us: 2_500 };
        let clean_spread = wan_frame_spread_us(60, true);
        assert_eq!(clean_spread, 6_999);
        assert_eq!(vsync_lead_us(4_000, 32_000, clean_spread, 2_500), 31_499);
        let clean_target = 100_000i128 - 31_499;
        assert_eq!(compute_vsync_slew_us(clean_target, v_legacy, stream_60, 4_000, 32_000, clean_spread, true), Some(0));
        // 2 ms late relative to WAN target -> pulls earlier by -1000 us.
        assert_eq!(
            compute_vsync_slew_us(clean_target + 2_000, v_legacy, stream_60, 4_000, 32_000, clean_spread, true),
            Some(-1_000)
        );

        // Degraded WAN (60% pacer spread = 9_999 us) with live viewer margin 5_500 us:
        let v_live = VsyncDatagram { next_vsync_host_us: 100_000, period_us: 16_667, margin_us: 5_500 };
        let degraded_spread = wan_frame_spread_us(60, false);
        assert_eq!(degraded_spread, 9_999);
        assert_eq!(vsync_lead_us(4_000, 32_000, degraded_spread, 5_500), 35_499);
        let degraded_target = 100_000i128 - 35_499;
        assert_eq!(
            compute_vsync_slew_us(degraded_target, v_live, stream_60, 4_000, 32_000, degraded_spread, true),
            Some(0)
        );

        // Extreme values clamp lead time to 150 ms.
        assert_eq!(vsync_lead_us(50_000, 400_000, 30_000, 30_000), MAX_VSYNC_LEAD_US);
    }
}
