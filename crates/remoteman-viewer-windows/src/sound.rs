//! Desktop sound played through WASAPI backed directly by [`remoteman_audio::JitterBuffer`].
//!
//! Incoming Opus packets (including RFC-2198 RED redundant payloads) arrive via
//! [`Player::push_packet`] with monotonic microsecond timestamps and are handed off through a
//! zero-allocation recycled buffer inbox so the network receive loop never blocks on audio
//! decoding. A dedicated WASAPI event-driven render thread drains incoming packets into
//! [`JitterBuffer`], pulls interleaved 48 kHz stereo `f32` PCM (with adaptive 20–80 ms playout
//! depth, bit-exact single-packet RED recovery, out-of-order reassembly, Opus PLC, and
//! Catmull-Rom micro-resampling), and writes straight to the default Windows audio output.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use remoteman_audio::{Channels, JITTER_FRAMES, JitterBuffer, JitterStats, SAMPLE_RATE};
use remoteman_core::media::Packet;
use windows::Win32::Foundation::{CloseHandle, HANDLE, S_FALSE, S_OK};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

/// Stereo 48 kHz, matching the host speaker stream.
const CHANNELS: usize = 2;
/// Maximum packets buffered in the handoff inbox if the audio endpoint temporarily stalls.
const MAX_INBOX_PACKETS: usize = 64;
/// Maximum recycled packet buffers kept to eliminate steady-state heap allocations.
const MAX_FREE_BUFS: usize = 32;
/// Default capacity per recycled Opus packet buffer.
const DEFAULT_PKT_CAP: usize = 256;
/// Fallback WASAPI buffer duration (20 ms, in 100 ns units) when event-driven mode is unavailable.
const FALLBACK_BUFFER_100NS: i64 = 200_000;
/// Maximum WASAPI wait per iteration so shutdown and periodic logging stay responsive.
const EVENT_WAIT_MS: u32 = 20;

/// Owned Windows kernel event handle, closed automatically when the last reference drops.
struct EventHandle(HANDLE);

// SAFETY: Win32 kernel event handles are thread-safe and intended for cross-thread signaling.
unsafe impl Send for EventHandle {}
unsafe impl Sync for EventHandle {}

impl EventHandle {
    fn new(manual_reset: bool) -> Result<Self> {
        // SAFETY: creating an unnamed kernel event with default security attributes.
        let handle = unsafe { CreateEventW(None, manual_reset, false, None) }.context("create WASAPI event")?;
        Ok(Self(handle))
    }

    fn signal(&self) {
        // SAFETY: `self.0` is a valid event handle owned by this struct.
        let _ = unsafe { SetEvent(self.0) };
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: closing the unique handle owned by this `EventHandle`.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

struct Incoming {
    seq: u32,
    start: bool,
    is_red: bool,
    arrival_us: u64,
    data: Vec<u8>,
}

/// Bounded packet handoff queue with a recycled `Vec<u8>` pool for zero steady-state allocations.
struct Inbox {
    queue: VecDeque<Incoming>,
    free: Vec<Vec<u8>>,
}

impl Inbox {
    fn new() -> Self {
        let mut free = Vec::with_capacity(MAX_FREE_BUFS);
        for _ in 0..8 {
            free.push(Vec::with_capacity(DEFAULT_PKT_CAP));
        }
        Self { queue: VecDeque::with_capacity(MAX_INBOX_PACKETS), free }
    }

    fn push(&mut self, seq: u32, start: bool, data: &[u8], is_red: bool, arrival_us: u64) {
        if self.queue.len() >= MAX_INBOX_PACKETS
            && let Some(mut old) = self.queue.pop_front()
            && self.free.len() < MAX_FREE_BUFS
        {
            old.data.clear();
            self.free.push(old.data);
        }
        let mut buf = self.free.pop().unwrap_or_else(|| Vec::with_capacity(data.len().max(DEFAULT_PKT_CAP)));
        buf.clear();
        buf.extend_from_slice(data);
        self.queue.push_back(Incoming { seq, start, is_red, arrival_us, data: buf });
    }

    fn recycle(&mut self, spare: &mut Vec<Vec<u8>>) {
        for mut buf in spare.drain(..) {
            if self.free.len() < MAX_FREE_BUFS {
                buf.clear();
                self.free.push(buf);
            }
        }
    }
}

/// Lock-free atomic snapshot of [`JitterStats`] updated by the WASAPI render thread.
#[derive(Default)]
struct AtomicJitterStats {
    played: AtomicU64,
    concealed: AtomicU64,
    late: AtomicU64,
    skipped: AtomicU64,
    target_depth_frames: AtomicU32,
    queued_frames: AtomicU32,
    jitter_us: AtomicU64,
    red_recovered: AtomicU64,
    dropped: AtomicU64,
    rate_ppm: AtomicI32,
}

impl AtomicJitterStats {
    fn store(&self, s: JitterStats) {
        self.played.store(s.played, Ordering::Relaxed);
        self.concealed.store(s.concealed, Ordering::Relaxed);
        self.late.store(s.late, Ordering::Relaxed);
        self.skipped.store(s.skipped, Ordering::Relaxed);
        self.target_depth_frames.store(s.target_depth_frames, Ordering::Relaxed);
        self.queued_frames.store(s.queued_frames, Ordering::Relaxed);
        self.jitter_us.store(s.jitter_us, Ordering::Relaxed);
        self.red_recovered.store(s.red_recovered, Ordering::Relaxed);
        self.dropped.store(s.dropped, Ordering::Relaxed);
        self.rate_ppm.store(s.rate_ppm, Ordering::Relaxed);
    }

    fn load(&self) -> JitterStats {
        JitterStats {
            played: self.played.load(Ordering::Relaxed),
            concealed: self.concealed.load(Ordering::Relaxed),
            late: self.late.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            target_depth_frames: self.target_depth_frames.load(Ordering::Relaxed),
            queued_frames: self.queued_frames.load(Ordering::Relaxed),
            jitter_us: self.jitter_us.load(Ordering::Relaxed),
            red_recovered: self.red_recovered.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            rate_ppm: self.rate_ppm.load(Ordering::Relaxed),
        }
    }
}

pub struct Player {
    inbox: Arc<Mutex<Inbox>>,
    stats: Arc<AtomicJitterStats>,
    packets: Arc<AtomicU32>,
    quit: Arc<AtomicBool>,
    stop_event: Arc<EventHandle>,
    started: Instant,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// Open the default Windows audio output and start event-driven [`JitterBuffer`] playback.
    /// Fails if there is no output device or no Opus decoder.
    pub fn start() -> Result<Self> {
        let jitter = JitterBuffer::new(Channels::Stereo, JITTER_FRAMES).context("create audio jitter buffer")?;
        let initial_stats = jitter.stats();
        let inbox = Arc::new(Mutex::new(Inbox::new()));
        let stats = Arc::new(AtomicJitterStats::default());
        stats.store(initial_stats);
        let packets = Arc::new(AtomicU32::new(0));
        let quit = Arc::new(AtomicBool::new(false));
        let stop_event = Arc::new(EventHandle::new(true)?);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String>>();

        let t_inbox = Arc::clone(&inbox);
        let t_stats = Arc::clone(&stats);
        let t_packets = Arc::clone(&packets);
        let t_quit = Arc::clone(&quit);
        let t_stop = Arc::clone(&stop_event);

        let thread = std::thread::Builder::new().name("sound".into()).spawn(move || {
            if let Err(e) = play(jitter, t_inbox, t_stats, t_packets, t_quit, t_stop, &ready_tx) {
                if ready_tx.send(Err(anyhow::anyhow!("{e:#}"))).is_err() {
                    say!("sound: stopped: {e:#}");
                }
            }
        })?;

        let device = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(device)) => device,
            Ok(Err(e)) => {
                quit.store(true, Ordering::Relaxed);
                stop_event.signal();
                let _ = thread.join();
                return Err(e);
            }
            Err(_) => {
                quit.store(true, Ordering::Relaxed);
                stop_event.signal();
                anyhow::bail!("the sound device didn't answer");
            }
        };
        say!("sound: playing through {device}");
        Ok(Self { inbox, stats, packets, quit, stop_event, started: Instant::now(), thread: Some(thread) })
    }

    /// Push one network audio packet (plain Opus or RFC-2198 RED) with monotonic arrival timestamp
    /// in microseconds. Never blocks on audio decoding.
    pub fn push_packet(&self, seq: u32, start: bool, data: &[u8], is_red: bool, arrival_us: u64) {
        self.packets.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut inbox) = self.inbox.lock() {
            inbox.push(seq, start, data, is_red, arrival_us);
        }
    }

    /// Legacy packet push without RED flag (timestamps locally from [`Self::started`]).
    #[allow(dead_code)]
    pub fn push(&self, packet: &Packet) {
        let arrival_us = self.started.elapsed().as_micros() as u64;
        self.push_packet(packet.seq, packet.start, &packet.data, false, arrival_us);
    }

    /// Live snapshot of [`JitterBuffer`] playout telemetry and RED recovery counters.
    pub fn stats(&self) -> JitterStats {
        self.stats.load()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Relaxed);
        self.stop_event.signal();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn drain_inbox(
    inbox: &Mutex<Inbox>,
    jitter: &mut JitterBuffer,
    local_queue: &mut VecDeque<Incoming>,
    local_free: &mut Vec<Vec<u8>>,
) {
    if let Ok(mut guard) = inbox.lock() {
        if guard.queue.is_empty() {
            return;
        }
        std::mem::swap(&mut guard.queue, local_queue);
    }
    for item in local_queue.drain(..) {
        jitter.push_packet(item.seq, item.start, &item.data, item.is_red, item.arrival_us);
        local_free.push(item.data);
    }
    if !local_free.is_empty()
        && let Ok(mut guard) = inbox.lock()
    {
        guard.recycle(local_free);
    }
}

/// RAII guard balancing `CoInitializeEx` with `CoUninitialize` on the WASAPI worker thread.
struct ComGuard(bool);

impl ComGuard {
    fn init_mta() -> Self {
        // SAFETY: initializes COM in the multithreaded apartment for the current worker thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the matching successful `CoInitializeEx` (`S_OK` or `S_FALSE`) on
            // this thread after all COM interfaces created later in the scope have been dropped.
            unsafe { CoUninitialize() };
        }
    }
}

fn play(
    mut jitter: JitterBuffer,
    inbox: Arc<Mutex<Inbox>>,
    stats: Arc<AtomicJitterStats>,
    packets: Arc<AtomicU32>,
    quit: Arc<AtomicBool>,
    stop_event: Arc<EventHandle>,
    ready: &mpsc::Sender<Result<String>>,
) -> Result<()> {
    let _com = ComGuard::init_mta();
    // SAFETY: COM is initialized on this thread by `_com` (which drops last, after all COM
    // interfaces below); every WASAPI buffer slice is bounded by the exact frame count returned
    // by `GetBufferSize()` / requested from `GetBuffer()`.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("no audio devices")?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).context("no sound output on this PC")?;
        let format = WAVEFORMATEX {
            // IEEE float, 48 kHz stereo.
            wFormatTag: 3,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * CHANNELS as u32 * 4,
            nBlockAlign: CHANNELS as u16 * 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let base_flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

        // Prefer low-latency event-driven shared mode (`hnsBufferDuration = 0` selects the
        // minimum glitch-free period buffer, typically 10–20 ms). If an unusual endpoint rejects
        // `EVENTCALLBACK` or `SetEventHandle`, activate a fresh `IAudioClient` in timed polling
        // mode so driver state is never reused across failed initialization attempts.
        let audio_event = EventHandle::new(false)?;
        let (client, event_driven) = {
            let ev_client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("open the sound output")?;
            let ev_ok = ev_client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    base_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    0,
                    0,
                    &format,
                    None,
                )
                .and_then(|()| ev_client.SetEventHandle(audio_event.raw()))
                .is_ok();
            if ev_ok {
                (ev_client, true)
            } else {
                drop(ev_client);
                let poll_client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("open the sound output")?;
                poll_client
                    .Initialize(AUDCLNT_SHAREMODE_SHARED, base_flags, FALLBACK_BUFFER_100NS, 0, &format, None)
                    .context("set the sound output up")?;
                (poll_client, false)
            }
        };

        let buffer_frames = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        // Pre-allocate render scratch once for zero per-frame allocations in the audio loop.
        let mut render_buf = vec![0.0f32; buffer_frames as usize * CHANNELS];
        let mut local_queue = VecDeque::with_capacity(MAX_INBOX_PACKETS);
        let mut local_free = Vec::with_capacity(MAX_FREE_BUFS);

        // Prime the WASAPI buffer with silence before `Start()` as required by event-driven render.
        if buffer_frames > 0 {
            let ptr = render.GetBuffer(buffer_frames)?;
            std::slice::from_raw_parts_mut(ptr as *mut f32, buffer_frames as usize * CHANNELS).fill(0.0);
            render.ReleaseBuffer(buffer_frames, 0)?;
        }

        client.Start()?;
        let mode = if event_driven { "event-driven" } else { "polling" };
        let _ = ready.send(Ok(format!(
            "the default output, 48 kHz stereo ({mode}, {} ms buffer, JitterBuffer + RED)",
            buffer_frames * 1000 / SAMPLE_RATE.max(1)
        )));

        let handles = [stop_event.raw(), audio_event.raw()];
        let mut written_frames = 0u64;
        let mut logged = Instant::now();
        // In polling fallback, cap queued WASAPI padding to ~20 ms so latency stays minimal even if
        // the endpoint allocated a larger buffer.
        let poll_target_frames = (SAMPLE_RATE / 50).min(buffer_frames);

        while !quit.load(Ordering::Relaxed) {
            if event_driven {
                let _ = WaitForMultipleObjects(&handles, false, EVENT_WAIT_MS);
            } else {
                let _ = WaitForMultipleObjects(&handles[..1], false, 5);
            }
            if quit.load(Ordering::Relaxed) {
                break;
            }

            drain_inbox(&inbox, &mut jitter, &mut local_queue, &mut local_free);

            let padding = client.GetCurrentPadding()?;
            let avail = if event_driven {
                buffer_frames.saturating_sub(padding)
            } else {
                poll_target_frames.saturating_sub(padding)
            };
            if avail > 0 {
                let samples = avail as usize * CHANNELS;
                let pcm = &mut render_buf[..samples];
                jitter.pull(pcm);
                let ptr = render.GetBuffer(avail)?;
                let out = std::slice::from_raw_parts_mut(ptr as *mut f32, samples);
                out.copy_from_slice(pcm);
                render.ReleaseBuffer(avail, 0)?;
                written_frames += u64::from(avail);
            }

            let snap = jitter.stats();
            stats.store(snap);

            if logged.elapsed() >= Duration::from_secs(10) {
                logged = Instant::now();
                say!(
                    "sound: {} packets, {written_frames} frames played, target {} ms, queued {} ms, jitter {:.1} ms, RED recovered {}, concealed {}, dropped {}, rate {:+} ppm",
                    packets.load(Ordering::Relaxed),
                    snap.target_depth_frames * 10,
                    snap.queued_frames * 10,
                    snap.jitter_us as f64 / 1000.0,
                    snap.red_recovered,
                    snap.concealed,
                    snap.dropped,
                    snap.rate_ppm,
                );
            }
        }
        let _ = client.Stop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoteman_audio::{Encoder, FRAME_SAMPLES, FRAME_US, red};

    fn encode_tone(frames: usize) -> Vec<Vec<u8>> {
        let mut enc = Encoder::new(Channels::Stereo).unwrap();
        (0..frames)
            .map(|p| {
                let pcm: Vec<f32> = (0..FRAME_SAMPLES)
                    .flat_map(|i| {
                        let v = 0.4 * (2.0 * std::f32::consts::PI * 440.0 * (p * FRAME_SAMPLES + i) as f32 / SAMPLE_RATE as f32).sin();
                        [v, v]
                    })
                    .collect();
                let mut out = [0u8; 1275];
                let n = enc.encode_to_slice(&pcm, &mut out).unwrap();
                out[..n].to_vec()
            })
            .collect()
    }

    #[test]
    fn inbox_and_jitter_buffer_recover_single_loss_with_red_and_zero_concealment() {
        let packets = encode_tone(20);
        let inbox = Mutex::new(Inbox::new());
        let mut jb = JitterBuffer::new(Channels::Stereo, JITTER_FRAMES).unwrap();
        let mut local_queue = VecDeque::new();
        let mut local_free = Vec::new();
        let mut render_buf = vec![0.0f32; FRAME_SAMPLES * CHANNELS];

        let mut packer = red::RedPacker::default();
        for (i, pkt) in packets.iter().enumerate() {
            let seq = 100 + i as u32;
            let (payload, is_red) = packer.pack(seq, pkt, true);
            // Drop packet 6 on the wire; packet 7 carries RED(prev=6, curr=7).
            if i == 6 {
                continue;
            }
            inbox.lock().unwrap().push(seq, i == 0, &payload, is_red, i as u64 * FRAME_US);
            drain_inbox(&inbox, &mut jb, &mut local_queue, &mut local_free);
            if i >= JITTER_FRAMES {
                jb.pull(&mut render_buf);
            }
        }
        // Drain remaining buffered frames.
        for _ in 0..JITTER_FRAMES {
            jb.pull(&mut render_buf);
        }
        let s = jb.stats();
        assert_eq!(s.red_recovered, 1, "RED must recover dropped packet 6 bit-exact");
        assert_eq!(s.concealed, 0, "no PLC needed when RED recovers single-packet loss");
        assert_eq!(s.played, 20);
        assert!(inbox.lock().unwrap().free.len() <= MAX_FREE_BUFS);
    }

    #[test]
    fn inbox_reorders_out_of_order_packets_and_drops_duplicates() {
        let packets = encode_tone(8);
        let inbox = Mutex::new(Inbox::new());
        let mut jb = JitterBuffer::new(Channels::Stereo, JITTER_FRAMES).unwrap();
        let mut local_queue = VecDeque::new();
        let mut local_free = Vec::new();
        let mut render_buf = vec![0.0f32; FRAME_SAMPLES * CHANNELS];

        // Push 0, 2, 1 (out of order) + duplicate 1, then 3..8.
        let order = [0usize, 2, 1, 1, 3, 4, 5, 6, 7];
        for (step, &idx) in order.iter().enumerate() {
            inbox.lock().unwrap().push(idx as u32, idx == 0, &packets[idx], false, step as u64 * FRAME_US);
        }
        drain_inbox(&inbox, &mut jb, &mut local_queue, &mut local_free);
        for _ in 0..8 {
            jb.pull(&mut render_buf);
        }
        let s = jb.stats();
        assert_eq!(s.played, 8);
        assert_eq!(s.concealed, 0);
        assert_eq!(s.late, 1, "duplicate packet 1 counted as late/dropped");
    }

    #[test]
    fn atomic_jitter_stats_roundtrip() {
        let raw = JitterStats {
            played: 120,
            concealed: 2,
            late: 3,
            skipped: 1,
            target_depth_frames: 4,
            queued_frames: 3,
            jitter_us: 3_400,
            red_recovered: 9,
            dropped: 4,
            rate_ppm: -500,
        };
        let atomic = AtomicJitterStats::default();
        atomic.store(raw);
        assert_eq!(atomic.load(), raw);
    }
}
