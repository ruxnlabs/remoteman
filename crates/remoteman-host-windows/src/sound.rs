//! Sound. The desktop's sound to the device: what the default output plays is recorded back
//! from it (WASAPI loopback) and sent as Opus, set up as the Linux host sets it up: 48 kHz,
//! 10 ms a packet, restricted low delay. Stereo, or 5.1 or 7.1 when the device can play it and
//! the output being recorded has that many channels (a 7.1 output, or Steam's speakers set to
//! 7.1 in Windows' Sound settings): Windows doesn't spread stereo over more speakers, so asking
//! a stereo output for more would only send silence. And the device's microphone to the desktop:
//! its mono Opus packets are played into a virtual sound device whose other end programs can
//! record from. That device is not ours (a kernel driver would need a paid signature): it is
//! Valve's "Steam Streaming Microphone" if Steam is installed, or VB-Audio's cable.
//!
//! Loopback records nothing while nothing plays, and digital silence while a program holds
//! the output open without playing: neither is sent. The first packet after such a pause is
//! marked as a start, as the protocol asks.
//!
//! The default output is followed when the user picks another. Not done: making "Steam
//! Streaming Speakers" the output so that the PC itself stays quiet.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use remoteman_audio::{Channels, Decoder, Encoder, FRAME_SAMPLES};
use remoteman_core::Message;
pub use remoteman_audio::{FRAME_US, SAMPLE_RATE};
use remoteman_core::host::Link;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ};
use windows::core::BSTR;

/// The largest packet Opus makes for one frame.
const MAX_PACKET: usize = 1275;
/// Frames left out after the format changes (50 ms), while the device learns the new one.
const FORMAT_HEAD_START: u32 = 5;
/// This many silent frames in a row (half a second) and sending pauses.
const SILENCE_FRAMES: u32 = 50;
/// How often the capture thread checks whether Windows' default output endpoint changed.
const DEFAULT_OUTPUT_CHECK: Duration = Duration::from_secs(1);
/// Loopback poll interval (with `timeBeginPeriod(1)` active, 2 ms keeps audio latency low
/// without busy-spinning).
const LOOPBACK_POLL: Duration = Duration::from_millis(2);

const STREAM_LOOPBACK: u32 = 0x0002_0000;
/// Windows converts between our format and the device's own.
const STREAM_CONVERT: u32 = 0x8000_0000 | 0x0800_0000;
const BUFFER_SILENT: u32 = 0x2;
/// `WAVE_FORMAT_IEEE_FLOAT`.
const FLOAT: u16 = 3;

fn float_format(channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX { wFormatTag: FLOAT, nChannels: channels, nSamplesPerSec: SAMPLE_RATE, nAvgBytesPerSec: SAMPLE_RATE * 4 * channels as u32, nBlockAlign: 4 * channels, wBitsPerSample: 32, cbSize: 0 }
}

/// `WAVE_FORMAT_EXTENSIBLE`.
const EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
const FLOAT_SUBTYPE: windows::core::GUID = windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// Which speakers the channels are, in `Channels`' order: front left, front right, centre, LFE,
/// back left, back right (`KSAUDIO_SPEAKER_5POINT1`), then side left and side right
/// (`KSAUDIO_SPEAKER_7POINT1_SURROUND`). Windows interleaves channels in the order of the bits.
fn speaker_mask(layout: Channels) -> u32 {
    match layout {
        Channels::Surround51 => 0x3F,
        Channels::Surround71 => 0x63F,
        Channels::Mono => 0x4,
        Channels::Stereo => 0x3,
    }
}

/// 32-bit float at 48 kHz with the speakers named, for 5.1 and 7.1.
fn surround_format(layout: Channels) -> WAVEFORMATEXTENSIBLE {
    let n = layout.count() as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: EXTENSIBLE,
            nChannels: n,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 4 * n as u32,
            nBlockAlign: 4 * n,
            wBitsPerSample: 32,
            cbSize: (std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: speaker_mask(layout),
        SubFormat: FLOAT_SUBTYPE,
    }
}

fn com() {
    // SAFETY: plain call; a thread that already has COM set up is told so and that is fine.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM is set up on this thread.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.context("Windows' list of sound devices")
}

fn name_of(device: &IMMDevice) -> String {
    // SAFETY: plain COM calls on a live device.
    unsafe { device.OpenPropertyStore(STGM_READ).and_then(|store| store.GetValue(&PKEY_Device_FriendlyName)) }.ok().and_then(|v| BSTR::try_from(&v).ok()).map(|b| b.to_string()).unwrap_or_default()
}

/// What the sound datagrams carry, for the device: Opus at 48 kHz in 10 ms packets, in `layout`.
pub fn format_message(layout: Channels) -> Message {
    Message::SoundFormat { codec: "opus".into(), rate: SAMPLE_RATE, channels: layout.count() as u8, frame_us: FRAME_US as u32 }
}

/// The desktop's sound, going to the device. Dropping it stops it.
pub struct Speaker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    layout: Channels,
}

impl Speaker {
    /// Start sending, in as many channels as the device plays (`wanted`: 2, 6 or 8) and the
    /// output being recorded has, whichever is fewer.
    pub fn start(link: Link, wanted: usize) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(String, Channels, usize)>>();
        let s = stop.clone();
        let thread = std::thread::Builder::new().name("sound".into()).spawn(move || {
            let _mmcss = crate::priority::boost_current_thread(Some("Pro Audio"));
            com();
            let cached_enum = enumerator().ok();
            let opened = open_loopback(wanted);
            let (client, capture, id, layout) = match opened {
                Ok(o) => {
                    let _ = ready_tx.send(Ok((o.name, o.layout, o.available)));
                    (o.client, o.capture, o.id, o.layout)
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            match record(client, capture, id, layout, wanted, cached_enum.as_ref(), &link, &s) {
                Ok((packets, bytes, pauses)) => tracing::info!(packets, kilobytes = bytes / 1000, pauses, "the desktop's sound no longer goes to the device"),
                Err(e) => tracing::warn!("the desktop's sound stopped: {e:#}"),
            }
        })?;
        let (name, layout, available) = ready_rx.recv().context("the sound's thread died")??;
        tracing::info!(output = name.as_str(), channels = layout.count(), device_plays = wanted, output_has = available, "the desktop's sound goes to the device");
        if layout.count() < wanted.min(8) {
            tracing::info!("the device plays {wanted} channels and \"{name}\" has {available}: for surround, set it (or Steam Streaming Speakers) to 5.1 or 7.1 in Windows' Sound settings");
        }
        Ok(Self { stop, thread: Some(thread), layout })
    }

    /// The channels being sent, as they were at the start (a later change of output that
    /// changes them is announced to the device by the sound's own thread).
    pub fn layout(&self) -> Channels {
        self.layout
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// An output to record instead of the default one: set while the PC's speakers are switched to
/// Steam's for a device that listens (`speakers.rs`), so the recording doesn't depend on what
/// Windows says the default is for this process.
pub static RECORD_FROM: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn record_from() -> Option<String> {
    RECORD_FROM.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The default output's id, to notice when the user picks another. Reuses the caller's
/// `IMMDeviceEnumerator` when available to avoid creating COM enumerators on the audio thread.
fn default_output(cached: Option<&IMMDeviceEnumerator>) -> Option<String> {
    if let Some(id) = record_from() {
        return Some(id);
    }
    // Under the SYSTEM service, impersonate the signed-in console user when querying the default
    // render endpoint so we record the same output (e.g. headset) that speakers.rs mutes.
    let read = || unsafe {
        let owned;
        let enum_ref = match cached {
            Some(e) => e,
            None => {
                owned = enumerator().ok()?;
                &owned
            }
        };
        let device = enum_ref.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let id = device.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        text
    };
    crate::desk::as_console_user(read).flatten().or_else(read)
}

/// The default output, recorded back.
struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    name: String,
    id: String,
    /// The channels recorded and sent.
    layout: Channels,
    /// How many channels the output itself has.
    available: usize,
}

/// Open the default output for recording, in as many channels as both it and the device have.
fn open_loopback(wanted: usize) -> Result<Loopback> {
    // SAFETY: COM calls as documented, on this thread's own objects; the format outlives the
    // call that reads it.
    unsafe {
        let device = match record_from() {
            Some(id) => enumerator()?.GetDevice(&windows::core::HSTRING::from(id)).context("the sound output to record has gone")?,
            None => {
                let console_dev = crate::desk::as_console_user(|| enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole).map_err(anyhow::Error::from));
                match console_dev {
                    Some(Ok(d)) => d,
                    _ => enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole).context("this computer has no sound output to record from")?,
                }
            }
        };
        let name = name_of(&device);
        let id = device.GetId().ok().and_then(|i| {
            let t = i.to_string().ok();
            CoTaskMemFree(Some(i.0 as *const _));
            t
        }).unwrap_or_default();
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("opening the sound output")?;
        // The channels the output mixes to, which is what programs play into.
        let available = match client.GetMixFormat() {
            Ok(mix) if !mix.is_null() => {
                let n = (*mix).nChannels as usize;
                CoTaskMemFree(Some(mix as *const _));
                n
            }
            _ => 2,
        };
        let layout = Channels::speaker(wanted, available);
        let stereo = float_format(2);
        let surround = surround_format(layout);
        let format: *const WAVEFORMATEX = if layout == Channels::Stereo { &stereo as *const WAVEFORMATEX } else { &surround as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX };
        // A fifth of a second of room; it is emptied every few milliseconds.
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, STREAM_LOOPBACK | STREAM_CONVERT, 2_000_000, 0, format, None).context("recording the sound output back")?;
        let capture: IAudioCaptureClient = client.GetService().context("the recording side of the sound output")?;
        client.Start().context("starting to record the sound output")?;
        Ok(Loopback { client, capture, name, id, layout, available })
    }
}

/// Record until told to stop, following the default output when the user picks another (the
/// first packet from the new one is marked as a start, and if it has other channels, the
/// device is told the new format first). Says how many packets went, their bytes, and how many
/// pauses.
#[allow(clippy::too_many_arguments)]
fn record(mut client: IAudioClient, mut capture: IAudioCaptureClient, mut id: String, mut layout: Channels, wanted: usize, cached_enum: Option<&IMMDeviceEnumerator>, link: &Link, stop: &AtomicBool) -> Result<(u64, u64, u32)> {
    let mut encoder = Encoder::new(layout)?;
    let mut channels = layout.count();
    let mut pending: Vec<f32> = Vec::with_capacity(FRAME_SAMPLES * channels * 8);
    let mut pending_pos: usize = 0;
    let mut last_default_check = Instant::now();
    let (mut seq, mut packets, mut bytes, mut pauses) = (0u32, 0u64, 0u64, 0u32);
    // When the next frame's first sample was captured, while the sound runs on unbroken.
    let mut next = None::<u64>;
    let mut silent = 0u32;
    let mut held = 0u32;
    // The output was changed under the recording (its speakers or format set anew, or its
    // driver restarted), and how many times it has been opened again since, in vain.
    let mut lost = false;
    let mut tries = 0u32;
    let mut out = [0u8; MAX_PACKET];
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(LOOPBACK_POLL);
        // Once a second: is the default output still the one being recorded?
        let check_default = !lost && last_default_check.elapsed() >= DEFAULT_OUTPUT_CHECK;
        if check_default {
            last_default_check = Instant::now();
        }
        if lost || (check_default && default_output(cached_enum).is_some_and(|now| now != id)) {
            // SAFETY: a live client.
            let _ = unsafe { client.Stop() };
            match open_loopback(wanted) {
                Ok(o) => {
                    let why = if lost { "the output was set up anew" } else { "the default output changed" };
                    tracing::info!(output = o.name.as_str(), channels = o.layout.count(), "{why}: its sound goes to the device now");
                    (lost, tries) = (false, 0);
                    (client, capture, id) = (o.client, o.capture, o.id);
                    if o.layout != layout {
                        layout = o.layout;
                        encoder = Encoder::new(layout)?;
                        channels = layout.count();
                        link.send_message(format_message(layout));
                        // The format goes on the control stream and the packets as datagrams:
                        // give it a head start, so the device isn't handed packets it would
                        // decode as the old format.
                        held = FORMAT_HEAD_START;
                    }
                    pending.clear();
                    pending_pos = 0;
                    next = None;
                    silent = 0;
                }
                // An output being set up anew may take a moment to come back: tried for 2 s.
                Err(_) if lost && tries < 40 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(e) => return Err(e.context("the default output changed and couldn't be recorded")),
            }
        }
        // SAFETY: the buffer is the capture client's between GetBuffer and ReleaseBuffer, and
        // holds `frames` frames of f32 in the layout it was opened with.
        let captured = unsafe {
            (|| -> windows::core::Result<()> {
                while capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let count = frames as usize * channels;
                    if flags & BUFFER_SILENT != 0 || data.is_null() {
                        pending.resize(pending.len() + count, 0.0);
                    } else {
                        pending.extend_from_slice(std::slice::from_raw_parts(data as *const f32, count));
                    }
                    capture.ReleaseBuffer(frames)?;
                }
                Ok(())
            })()
        };
        match captured {
            Ok(()) => {}
            Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => {
                tracing::info!("the sound output was set up anew (its speakers or format): recording it again");
                lost = true;
                continue;
            }
            Err(e) => return Err(e.into()),
        }
        let frame_len = FRAME_SAMPLES * channels;
        while pending.len().saturating_sub(pending_pos) >= frame_len {
            let waiting = ((pending.len() - pending_pos) / frame_len) as u64;
            let frame = &pending[pending_pos..pending_pos + frame_len];
            pending_pos += frame_len;
            if held > 0 {
                held -= 1;
                continue;
            }
            silent = if frame.iter().all(|s| s.abs() < 1e-6) { silent + 1 } else { 0 };
            if silent > SILENCE_FRAMES {
                if next.take().is_some() {
                    pauses += 1;
                }
                continue;
            }
            // This frame was captured about as long ago as there are frames waiting.
            let now = link.now_us().saturating_sub(waiting * FRAME_US);
            let (at, start) = match next {
                Some(at) if at.abs_diff(now) < 6 * FRAME_US => (at, false),
                _ => (now, true),
            };
            next = Some(at + FRAME_US);
            let n = encoder.encode_to_slice(frame, &mut out)?;
            link.send_sound(start, seq, at, &out[..n]);
            seq = seq.wrapping_add(1);
            packets += 1;
            bytes += n as u64;
        }
        if pending_pos == pending.len() {
            pending.clear();
            pending_pos = 0;
        } else if pending_pos >= frame_len * 4 {
            let rem = pending.len() - pending_pos;
            pending.copy_within(pending_pos.., 0);
            pending.truncate(rem);
            pending_pos = 0;
        }
    }
    // SAFETY: a live client.
    let _ = unsafe { client.Stop() };
    Ok((packets, bytes, pauses))
}

/// What a virtual device to play a microphone into is called, lower case: Valve's, VB-Audio's.
const MICROPHONE_SINKS: [&str; 2] = ["steam streaming microphone", "cable input"];

fn microphone_sink() -> Result<Option<(IMMDevice, String)>> {
    // SAFETY: COM calls on this thread's own objects.
    unsafe {
        let all = enumerator()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..all.GetCount()? {
            let device = all.Item(i)?;
            let name = name_of(&device);
            // For tests where neither is installed: REMOTEMAN_TEST_MIC_SINK names another output
            // to play the microphone into (the guest's speakers, recorded back by loopback).
            let test = std::env::var("REMOTEMAN_TEST_MIC_SINK").ok().filter(|t| !t.is_empty()).map(|t| t.to_lowercase());
            if MICROPHONE_SINKS.iter().any(|s| name.to_lowercase().contains(s)) || test.is_some_and(|t| name.to_lowercase().contains(&t)) {
                return Ok(Some((device, name)));
            }
        }
    }
    Ok(None)
}

/// The name of the device a client's microphone would be played into, if this computer has
/// one. Every output's name comes back too, for the log.
pub fn find_microphone_sink() -> (Option<String>, Vec<String>) {
    com();
    let found = microphone_sink().ok().flatten().map(|(_, name)| name);
    // SAFETY: as above.
    let all = unsafe {
        enumerator().and_then(|e| Ok(e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?)).map(|all| (0..all.GetCount().unwrap_or(0)).filter_map(|i| all.Item(i).ok()).map(|d| name_of(&d)).collect()).unwrap_or_default()
    };
    (found, all)
}

/// A device's microphone, played into the virtual device. Dropping it takes it away.
pub struct Microphone {
    packets: Option<mpsc::SyncSender<Vec<u8>>>,
    thread: Option<JoinHandle<()>>,
}

impl Microphone {
    pub fn start() -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(12);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String>>();
        let thread = std::thread::Builder::new().name("microphone".into()).spawn(move || {
            let _mmcss = crate::priority::boost_current_thread(Some("Pro Audio"));
            com();
            let (client, render, room, sink) = match open_sink() {
                Ok((client, render, room, name, sink)) => {
                    let _ = ready_tx.send(Ok(name));
                    (client, render, room, sink)
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            match play(&client, &render, room, sink, rx) {
                Ok((played, dropped, bad)) => tracing::info!(played, dropped_for_room = dropped, undecodable = bad, "the device's microphone is off the desktop"),
                Err(e) => tracing::warn!("the device's microphone stopped: {e:#}"),
            }
            // SAFETY: a live client.
            let _ = unsafe { client.Stop() };
        })?;
        let name = ready_rx.recv().context("the microphone's thread died")??;
        tracing::info!(into = name, "the device's microphone is on the desktop");
        Ok(Self { packets: Some(tx), thread: Some(thread) })
    }

    /// One Opus packet from the device. Never waits: with half a second of them unplayed the
    /// packet is left out.
    pub fn push(&self, packet: &[u8]) {
        if let Some(tx) = &self.packets {
            let _ = tx.try_send(packet.to_vec());
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.packets = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// How the virtual device is played into: the rate and channels of what is written, and
/// whether the device is held in exclusive mode.
#[derive(Clone, Copy, Debug)]
struct Sink {
    rate: u32,
    channels: u16,
    exclusive: bool,
}

/// The recording side of a virtual microphone named like `name` ("Microphone (Steam Streaming
/// Microphone)" for "Speakers (Steam Streaming Microphone)"): its shared format, as Windows
/// holds it, if there is one.
fn recording_side(name: &str) -> Option<(Vec<u8>, u32, u16)> {
    let inner = name.split_once('(').map(|(_, rest)| rest.trim_end_matches(')').trim().to_lowercase())?;
    // SAFETY: COM calls on this thread's own objects; the format is read within its size and
    // freed.
    unsafe {
        let all = enumerator().ok()?.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE).ok()?;
        for i in 0..all.GetCount().ok()? {
            let device = all.Item(i).ok()?;
            if !name_of(&device).to_lowercase().contains(&inner) {
                continue;
            }
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
            let format = client.GetMixFormat().ok()?;
            let size = size_of::<WAVEFORMATEX>() + (*format).cbSize as usize;
            let bytes = std::slice::from_raw_parts(format as *const u8, size).to_vec();
            let w = std::ptr::read_unaligned(format);
            let (rate, channels) = (w.nSamplesPerSec, w.nChannels);
            CoTaskMemFree(Some(format as *const _));
            return Some((bytes, rate, channels));
        }
        None
    }
}

fn open_sink() -> Result<(IAudioClient, IAudioRenderClient, u32, String, Sink)> {
    let (device, name) = microphone_sink()?.context("no virtual microphone to play into: install Steam (its \"Steam Streaming Microphone\") or VB-Audio's VB-CABLE")?;
    // SAFETY: COM calls as documented; the formats outlive the calls that read them.
    unsafe {
        // Steam's device copies the samples written to its playing side straight to its
        // recording side, without converting: with the playing side at 48 kHz stereo and the
        // recording side at 44.1 kHz mono (as Windows sets them up), a tone came out at 0.459
        // times its pitch (2026-11-19). So it is played in exclusive mode at the recording
        // side's rate, and the copy is exact.
        if let Some((_, rate, _)) = recording_side(&name) {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("opening the virtual microphone")?;
            // Valve's device takes 16-bit PCM only in exclusive mode (seen with --probe-mic),
            // and copies what it is given as it is, as 16-bit stereo at the recording side's
            // rate: whatever Windows says of the recording side's channels (mono, in the
            // guest), mono written there came out at twice its pitch with gaps, and stereo
            // came out right (2026-11-19).
            let channels = 2u16;
            let pcm16 = WAVEFORMATEX { wFormatTag: 1, nChannels: channels, nSamplesPerSec: rate, nAvgBytesPerSec: rate * channels as u32 * 2, nBlockAlign: channels * 2, wBitsPerSample: 16, cbSize: 0 };
            let wanted = &pcm16 as *const WAVEFORMATEX;
            let (mut period, mut least) = (0i64, 0i64);
            let _ = client.GetDevicePeriod(Some(&mut period), Some(&mut least));
            let buffer = (period.max(100_000) * 3).max(300_000);
            match client.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, 0, buffer, buffer, wanted, None) {
                Ok(()) => {
                    let room = client.GetBufferSize()?;
                    let render: IAudioRenderClient = client.GetService().context("the playing side of the virtual microphone")?;
                    // Silence in the whole buffer first, so it starts with no click.
                    let at = render.GetBuffer(room)?;
                    std::ptr::write_bytes(at, 0, room as usize * channels as usize * 2);
                    render.ReleaseBuffer(room, 0)?;
                    client.Start()?;
                    let sink = Sink { rate, channels, exclusive: true };
                    tracing::info!(?sink, "the virtual microphone is played at its recording side's rate, held by this host");
                    return Ok((client, render, room, name, sink));
                }
                Err(e) => tracing::warn!(rate, "the virtual microphone wouldn't be held at its recording side's rate ({e}); playing in shared mode, where its pitch may be off"),
            }
        }
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("opening the virtual microphone")?;
        let format = float_format(1);
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, STREAM_CONVERT, 500_000, 0, &format, None).context("playing into the virtual microphone")?;
        let room = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService().context("the playing side of the virtual microphone")?;
        client.Start()?;
        Ok((client, render, room, name, Sink { rate: SAMPLE_RATE, channels: 1, exclusive: false }))
    }
}

/// From 48 kHz to the sink's rate, by straight lines between samples (enough for a voice),
/// carrying where it is between packets.
struct Resampler {
    step: f64,
    at: f64,
    last: f32,
}

impl Resampler {
    fn new(to: u32) -> Self {
        Self { step: SAMPLE_RATE as f64 / to as f64, at: 0.0, last: 0.0 }
    }

    fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
            return;
        }
        // `at` counts from the sample before this packet's first (`last`).
        let n = input.len() as f64;
        while self.at < n {
            let i = self.at.floor() as usize;
            let t = (self.at - i as f64) as f32;
            let a = if i == 0 { self.last } else { input[i - 1] };
            let b = input[i];
            out.push(a + (b - a) * t);
            self.at += self.step;
        }
        self.at -= n;
        self.last = *input.last().unwrap_or(&0.0);
    }
}

/// Play packets as they come until the sender is dropped. Says how many frames were played,
/// trimmed because the render backlog exceeded 40 ms, and not decodable.
fn play(client: &IAudioClient, render: &IAudioRenderClient, room: u32, sink: Sink, packets: mpsc::Receiver<Vec<u8>>) -> Result<(u64, u64, u64)> {
    let mut decoder = Decoder::new(Channels::Mono)?;
    let (mut played, mut dropped, mut bad) = (0u64, 0u64, 0u64);
    let mut frame = [0f32; FRAME_SAMPLES];
    let mut resampler = Resampler::new(sink.rate);
    let mut mono: Vec<f32> = Vec::with_capacity(FRAME_SAMPLES * 2);
    let ch = sink.channels.max(1) as usize;
    // Cap software backlog at ~40 ms at the sink's rate so voice delay never balloons on WAN bursts.
    let most = (sink.rate / 1000 * 40) as usize;
    let mut waiting: std::collections::VecDeque<f32> = std::collections::VecDeque::with_capacity(most + FRAME_SAMPLES * 2);
    let mut decode_one = |packet: Vec<u8>, waiting: &mut std::collections::VecDeque<f32>| {
        if decoder.decode_to_slice(&packet, &mut frame, false).map_or(true, |n| n != FRAME_SAMPLES) {
            bad += 1;
            return;
        }
        mono.clear();
        resampler.run(&frame, &mut mono);
        // Trim oldest samples when backlog exceeds 40 ms so fresh speech plays with low delay.
        let total = waiting.len() + mono.len();
        if total > most {
            let excess = total - most;
            let trim = excess.min(waiting.len());
            waiting.drain(..trim);
            dropped += 1;
        }
        waiting.extend(mono.iter().copied());
        played += 1;
    };
    loop {
        match packets.recv_timeout(LOOPBACK_POLL) {
            Ok(p) => {
                decode_one(p, &mut waiting);
                // Drain any additional packets that arrived in the same burst before feeding WASAPI.
                while let Ok(p) = packets.try_recv() {
                    decode_one(p, &mut waiting);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        // SAFETY: the buffer is the render client's between GetBuffer and ReleaseBuffer, and
        // holds room for the frames asked for, `ch` f32 samples each.
        unsafe {
            let queued = client.GetCurrentPadding()?;
            let free = room.saturating_sub(queued);
            if sink.exclusive {
                // What has come, and silence only where the device would otherwise run dry
                // (less than 10 ms left in it): silence written whenever a packet is late
                // would cut holes in the sound.
                let low = sink.rate / 100;
                let n = (waiting.len() as u32).max(low.saturating_sub(queued)).min(free);
                if n == 0 {
                    continue;
                }
                // 16-bit PCM, as the device takes it in exclusive mode.
                let at = render.GetBuffer(n)? as *mut i16;
                for f in 0..n as usize {
                    let v = (waiting.pop_front().unwrap_or(0.0).clamp(-1.0, 1.0) * 32767.0).round() as i16;
                    for c in 0..ch {
                        *at.add(f * ch + c) = v;
                    }
                }
                render.ReleaseBuffer(n, 0)?;
            } else {
                let n = (free as usize).min(waiting.len());
                if n == 0 {
                    continue;
                }
                let at = render.GetBuffer(n as u32)? as *mut f32;
                for f in 0..n {
                    let v = waiting.pop_front().unwrap_or(0.0);
                    for c in 0..ch {
                        *at.add(f * ch + c) = v;
                    }
                }
                render.ReleaseBuffer(n as u32, 0)?;
            }
        }
    }
    Ok((played, dropped, bad))
}

/// `--probe-mic`: which formats the sides of the virtual microphone take in exclusive mode,
/// and their shared formats, for the log.
pub fn probe_formats() {
    com();
    let pcm = |rate: u32, channels: u16, bits: u16, float: bool| WAVEFORMATEX {
        wFormatTag: if float { FLOAT } else { 1 },
        nChannels: channels,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * channels as u32 * bits as u32 / 8,
        nBlockAlign: channels * bits / 8,
        wBitsPerSample: bits,
        cbSize: 0,
    };
    // SAFETY: COM calls on this thread's own objects; formats live through each call.
    unsafe {
        let Ok(e) = enumerator() else { return };
        for (flow, side) in [(eRender, "playing"), (eCapture, "recording")] {
            let Ok(all) = e.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { continue };
            for i in 0..all.GetCount().unwrap_or(0) {
                let Ok(device) = all.Item(i) else { continue };
                let name = name_of(&device);
                if !name.to_lowercase().contains("steam streaming") {
                    continue;
                }
                let Ok(client) = device.Activate::<IAudioClient>(CLSCTX_ALL, None) else { continue };
                let mix = client.GetMixFormat().ok().map(|f| {
                    let w = std::ptr::read_unaligned(f);
                    let (rate, channels, bits, tag) = (w.nSamplesPerSec, w.nChannels, w.wBitsPerSample, w.wFormatTag);
                    let s = format!("{rate} Hz {channels} ch {bits} bit tag {tag:#x}");
                    CoTaskMemFree(Some(f as *const _));
                    s
                });
                let mut taken = Vec::new();
                for rate in [44_100, 48_000, 96_000] {
                    for channels in [1u16, 2] {
                        for (bits, float) in [(16, false), (24, false), (32, false), (32, true)] {
                            let f = pcm(rate, channels, bits, float);
                            if client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &f, None).is_ok() {
                                taken.push(format!("{rate}/{channels}/{bits}{}", if float { "f" } else { "" }));
                            }
                        }
                    }
                }
                tracing::info!(side, name, shared = ?mix, exclusive = taken.join(" "), "virtual microphone formats");
            }
        }
    }
}
