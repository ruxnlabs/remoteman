//! Pure-Rust WAN gaming engines for the Android & Android TV viewer:
//! - RTT-adaptive pointer coalescing (`WanPointerCoalescer`) with 0 µs pre-click/key flush and a
//!   parked `Condvar` trailing-move flusher.
//! - Gaming Mode 2.0 configuration state machine (`compute_gaming_plan`) with clean baseline
//!   save/restore on disable.
//! - Choreographer Vsync-phase conversion onto host session time (`CLOCK_MONOTONIC` -> host µs).
//! - WAN telemetry array packing and RED audio flag unpacking.
//!
//! Kept free of JNI/NDK types so the entire module is unit-tested natively on any host OS.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use remoteman_core::wan_input::{GamingPlanInput, WanPointerCoalescer, compute_gaming_plan};
use remoteman_core::{Chroma, Client, Codec, Display, Event, Message, Mode, Placement, WanStats, media};

/// Number of `i64` elements returned by `Core.wanStats`.
pub const WAN_STATS_LEN: usize = 8;

/// Target decode + SurfaceFlinger presentation safety margin reported in `VsyncDatagram` (µs).
pub const VSYNC_MARGIN_US: u32 = 2_500;

/// Minimum and maximum accepted display refresh period in microseconds (1000 Hz .. 10 Hz).
const MIN_VSYNC_PERIOD_US: i32 = 1_000;
const MAX_VSYNC_PERIOD_US: i32 = 100_000;

/// Reject Vsync targets more than 500 ms away (stale or mismatched clock).
const MAX_VSYNC_DELTA_NS: i64 = 500_000_000;

/// Parse the comma-separated decoder list passed from `Decoders.kt`.
pub fn parse_modes(decoders: &str) -> Vec<Mode> {
    decoders
        .split(',')
        .filter_map(|d| match d.trim() {
            "av1" => Some(Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 }),
            "av1-8" => Some(Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 }),
            "hevc444" => Some(Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 }),
            "hevc" => Some(Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 }),
            "hevc-8" => Some(Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 }),
            _ => None,
        })
        .collect()
}

/// Parse the placement integer passed from `Placement.core` in Kotlin.
pub fn parse_placement(placement: i32) -> Placement {
    match placement {
        1 => Placement::Main,
        2 => Placement::Only,
        3 => Placement::Mirror,
        _ => Placement::Extend,
    }
}

/// Extract `(start, is_red)` flags for `JitterBuffer::push_packet`.
pub fn sound_flags_to_args(packet_start: bool, flags: u8) -> (bool, bool) {
    let start = packet_start || (flags & media::FLAG_START) != 0;
    let is_red = (flags & media::FLAG_RED) != 0;
    (start, is_red)
}

/// Pack [`WanStats`] into the 8-element `LongArray` returned by `Core.wanStats`:
/// `[repaired, nack_repaired, reorder_saved, max_datagram_size, rtt_p95_us, rtt_jitter_us,
/// freeze_ms_total, estimated_bps]`.
pub fn pack_wan_stats(s: &WanStats) -> [i64; WAN_STATS_LEN] {
    let clamp = |v: u64| v.min(i64::MAX as u64) as i64;
    [
        clamp(s.repaired),
        clamp(s.nack_repaired),
        clamp(s.reorder_saved),
        s.max_datagram_size as i64,
        clamp(s.rtt_p95_us),
        clamp(s.rtt_jitter_us),
        clamp(s.freeze_ms_total),
        clamp(s.estimated_bps),
    ]
}

/// Convert an Android `Choreographer` `frameTimeNanos` (or next-vsync timestamp in
/// `System.nanoTime()` / `CLOCK_MONOTONIC` nanoseconds) onto host session time in microseconds.
///
/// If `next_vsync_nanos <= now_nanos` (e.g., `Choreographer.doFrame`'s current frame timestamp),
/// advances forward by exact integer multiples of `period_micros` to the next upcoming Vsync.
/// Returns `Some((next_vsync_host_us, period_us, margin_us))` ready for `Client::send_vsync_phase`.
pub fn compute_vsync_phase(
    next_vsync_nanos: i64,
    now_nanos: i64,
    period_micros: i32,
    host_now_us: u64,
) -> Option<(u64, u32, u32)> {
    if host_now_us == 0 || !(MIN_VSYNC_PERIOD_US..=MAX_VSYNC_PERIOD_US).contains(&period_micros) {
        return None;
    }
    let period_ns = i64::from(period_micros) * 1_000;
    let mut delta_ns = next_vsync_nanos.saturating_sub(now_nanos);
    if delta_ns <= 0 {
        let behind = delta_ns.saturating_neg();
        let steps = (behind / period_ns).saturating_add(1);
        delta_ns = delta_ns.saturating_add(steps.saturating_mul(period_ns));
    }
    if delta_ns <= 0 || delta_ns >= MAX_VSYNC_DELTA_NS {
        return None;
    }
    let delta_us = ((delta_ns + 500) / 1_000) as u64;
    Some((host_now_us.wrapping_add(delta_us), period_micros as u32, VSYNC_MARGIN_US))
}

/// Saved pre-Gaming-Mode baseline restored cleanly when Gaming Mode is turned off.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedGamingBaseline {
    pub display: Display,
    pub decoders: Vec<Mode>,
    pub bitrate_limit: u32,
    pub downscaled: bool,
}

/// Per-session Gaming Mode 2.0 state machine wrapping [`compute_gaming_plan`].
#[derive(Debug, Clone)]
pub struct GamingSessionState {
    base_display: Display,
    base_decoders: Vec<Mode>,
    gaming_active: bool,
    saved: Option<SavedGamingBaseline>,
}

impl GamingSessionState {
    pub fn new(display: Display, decoders: Vec<Mode>) -> Self {
        Self { base_display: display, base_decoders: decoders, gaming_active: false, saved: None }
    }

    #[allow(dead_code)]
    pub fn is_active(&self) -> bool {
        self.gaming_active
    }

    /// Record a manual `Core.configure(...)` so future Gaming Mode enable/disable preserves the
    /// user's latest display geometry and codec preference.
    pub fn on_manual_configure(&mut self, display: Option<&Display>, decoders: Option<&[Mode]>) {
        if let Some(d) = display {
            self.base_display = *d;
            if let Some(saved) = self.saved.as_mut() {
                saved.display = *d;
                saved.downscaled = false;
            }
        }
        if let Some(modes) = decoders {
            self.base_decoders = modes.to_vec();
            if let Some(saved) = self.saved.as_mut() {
                saved.decoders = modes.to_vec();
            }
        }
    }

    /// Build the `Message::Configure` payload for toggling Gaming Mode 2.0 on or off.
    ///
    /// - On `on == true`: computes the shared [`compute_gaming_plan`] (preferring 8-bit SDR when
    ///   `!hdr_active` and MediaCodec supports 8-bit, AV1-first when hardware decoded, WAN bitrate
    ///   cap clamping, and optional 1080p short-side downscale on high-DPI displays over WAN),
    ///   saves the original settings once, and emits `Message::Configure { ..., gaming: Some(true) }`.
    /// - On `on == false`: restores the saved original display (if downscaled), decoders, and
    ///   bitrate cap cleanly alongside `gaming: Some(false)`.
    #[allow(clippy::too_many_arguments)]
    pub fn set_gaming_mode(
        &mut self,
        on: bool,
        width: i32,
        height: i32,
        refresh: i32,
        current_bitrate: i32,
        rtt_us: u64,
        hdr_active: bool,
        media_codec_8bit: bool,
    ) -> Message {
        if !on {
            self.gaming_active = false;
            if let Some(saved) = self.saved.take() {
                return Message::Configure {
                    display: saved.downscaled.then_some(saved.display),
                    bitrate: Some(saved.bitrate_limit),
                    decoders: (!saved.decoders.is_empty()).then_some(saved.decoders),
                    adapt: None,
                    gaming: Some(false),
                };
            }
            return Message::Configure {
                display: None,
                bitrate: None,
                decoders: None,
                adapt: None,
                gaming: Some(false),
            };
        }

        let prev_w = self.base_display.width;
        let prev_h = self.base_display.height;
        let prev_refresh = self.base_display.refresh;
        let eff_w = if width > 0 && height > 0 { width as u32 } else { self.base_display.width };
        let eff_h = if width > 0 && height > 0 { height as u32 } else { self.base_display.height };
        let eff_refresh = if refresh > 0 { refresh as u32 } else { self.base_display.refresh.max(1) };

        let dims_changed = (eff_w, eff_h, eff_refresh) != (prev_w, prev_h, prev_refresh);
        if width > 0 && height > 0 {
            self.base_display.width = eff_w;
            self.base_display.height = eff_h;
        }
        if refresh > 0 {
            self.base_display.refresh = eff_refresh;
        }

        let available_decoders = self
            .saved
            .as_ref()
            .map_or_else(|| self.base_decoders.clone(), |s| s.decoders.clone());
        let prefer_8bit_sdr = !hdr_active
            && (media_codec_8bit || available_decoders.iter().any(|m| m.depth == 8));
        let user_cap = current_bitrate.max(0) as u32;

        let plan = compute_gaming_plan(&GamingPlanInput {
            width: eff_w,
            height: eff_h,
            refresh: eff_refresh,
            rtt_us,
            current_bitrate_limit: user_cap,
            available_decoders: available_decoders.clone(),
            hdr_active,
            prefer_8bit_sdr,
        });

        let override_display = plan.downscale_size.map(|(dw, dh)| {
            let scale = if self.base_display.scale > 1.0 && eff_h > 0 {
                (self.base_display.scale * (dh as f32 / eff_h as f32)).max(1.0)
            } else {
                self.base_display.scale
            };
            Display {
                width: dw,
                height: dh,
                scale,
                refresh: eff_refresh,
                placement: self.base_display.placement,
                hdr: self.base_display.hdr,
                headroom: self.base_display.headroom,
            }
        });

        let was_downscaled = self.saved.as_ref().is_some_and(|s| s.downscaled);
        match self.saved.as_mut() {
            None => {
                self.saved = Some(SavedGamingBaseline {
                    display: self.base_display,
                    decoders: available_decoders,
                    bitrate_limit: user_cap,
                    downscaled: override_display.is_some(),
                });
            }
            Some(saved) => {
                saved.display = self.base_display;
                saved.downscaled = override_display.is_some();
            }
        }

        let display_msg = if let Some(d) = override_display {
            Some(d)
        } else if self.gaming_active && (dims_changed || was_downscaled) {
            Some(self.base_display)
        } else {
            None
        };

        self.gaming_active = true;
        Message::Configure {
            display: display_msg,
            bitrate: Some(plan.bitrate_limit),
            decoders: (!plan.decoders.is_empty()).then_some(plan.decoders),
            adapt: None,
            gaming: Some(plan.gaming_hint),
        }
    }
}

/// Transport sink for coalesced pointer events (implemented by `Client` on Android and by a
/// recorder in host unit tests).
pub trait PointerSink: Send + Sync + 'static {
    fn send_fps_relative(&self, dx: f32, dy: f32);
    fn send_absolute(&self, x: f32, y: f32);
}

impl PointerSink for Client {
    fn send_fps_relative(&self, dx: f32, dy: f32) {
        self.pointer_by_fps(dx, dy);
    }

    fn send_absolute(&self, x: f32, y: f32) {
        self.send(Event::PointerTo { x, y });
    }
}

/// Effective path RTT in microseconds for `client`, matching Swift `GamingMode.effectiveRttUs`
/// so transient connect-burst P50 spikes never push a healthy LAN into WAN mode.
pub(crate) fn effective_rtt_us(client: &Client) -> u64 {
    let ws = client.wan_stats();
    let latest_us = client.latest_round_trip_us().map_or(0, u64::from);
    let min_us = if ws.rtt_min_us > 0 { ws.rtt_min_us } else { u64::from(client.stats().round_trip_us) };
    remoteman_core::wan_input::effective_rtt_us(min_us, ws.rtt_p50_us, latest_us)
}

/// Latest measured path RTT in microseconds (delegates to [`effective_rtt_us`]).
#[allow(dead_code)]
pub fn latest_rtt_us(client: &Client) -> u64 {
    effective_rtt_us(client)
}

/// Current host session time in microseconds (0 until clocks synchronize).
#[allow(dead_code)]
pub fn host_clock_us(client: &Client) -> u64 {
    let mut rtt_us = 0u64;
    // SAFETY: `client` is a valid shared reference to a live `Client`, and `rtt_us` is a valid
    // writable stack local.
    unsafe { remoteman_core::ffi::rm_client_input_clock(std::ptr::from_ref(client), &mut rtt_us) }
}

/// Convert Android `Choreographer` Vsync nanoseconds against `CLOCK_MONOTONIC` onto host session
/// time and send `VsyncDatagram` when the host supports `vsync_phase_v1`.
#[allow(dead_code)]
pub fn send_client_vsync_phase(
    client: &Client,
    next_vsync_nanos: i64,
    now_nanos: i64,
    period_micros: i32,
) -> bool {
    if !client.host_has_vsync_phase() {
        return false;
    }
    let host_now_us = host_clock_us(client);
    let Some((next_vsync_host_us, period_us, margin_us)) =
        compute_vsync_phase(next_vsync_nanos, now_nanos, period_micros, host_now_us)
    else {
        return false;
    };
    client.send_vsync_phase(next_vsync_host_us, period_us, margin_us)
}

/// Snapshot extended WAN telemetry into the 8-element array expected by `Core.wanStats`.
#[allow(dead_code)]
pub fn client_wan_stats_array(client: &Client) -> [i64; WAN_STATS_LEN] {
    pack_wan_stats(&client.wan_stats())
}

/// Compute and send a live Gaming Mode 2.0 `Message::Configure` if the host supports `configure`.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn apply_gaming_mode(
    client: &Client,
    state: &mut GamingSessionState,
    on: bool,
    width: i32,
    height: i32,
    refresh: i32,
    current_bitrate: i32,
    hdr_active: bool,
    media_codec_8bit: bool,
) -> bool {
    if !client.host_has_feature("configure") {
        return false;
    }
    let rtt_us = effective_rtt_us(client);
    let msg = state.set_gaming_mode(
        on,
        width,
        height,
        refresh,
        current_bitrate,
        rtt_us,
        hdr_active,
        media_codec_8bit,
    );
    client.send_message(msg);
    true
}

struct PointerState {
    coalescer: WanPointerCoalescer,
    stopped: bool,
}

/// Per-session pointer coalescer with 0 µs pre-click/key flush and a parked `Condvar` worker that
/// flushes trailing WAN moves at their exact deadline without waking when idle.
pub struct PointerPipeline<S: PointerSink> {
    sink: Arc<S>,
    state: Arc<(Mutex<PointerState>, Condvar)>,
    flusher: Mutex<Option<JoinHandle<()>>>,
}

impl<S: PointerSink> PointerPipeline<S> {
    pub fn new(sink: Arc<S>) -> Self {
        let state = Arc::new((
            Mutex::new(PointerState { coalescer: WanPointerCoalescer::new(), stopped: false }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let worker_sink = Arc::clone(&sink);
        let flusher = std::thread::Builder::new()
            .name("remoteman-input-flush".into())
            .spawn(move || Self::flush_loop(worker_state, worker_sink))
            .ok();
        Self { sink, state, flusher: Mutex::new(flusher) }
    }

    fn flush_loop(state: Arc<(Mutex<PointerState>, Condvar)>, sink: Arc<S>) {
        let (lock, cvar) = &*state;
        let mut guard = lock.lock().unwrap();
        loop {
            if guard.stopped {
                return;
            }
            let Some(deadline) = guard.coalescer.next_deadline() else {
                guard = cvar.wait(guard).unwrap();
                continue;
            };
            let now = Instant::now();
            if now < deadline {
                let (g, _) = cvar.wait_timeout(guard, deadline - now).unwrap();
                guard = g;
                continue;
            }
            let (rel, abs) = guard.coalescer.poll_due(now);
            drop(guard);
            if let Some((dx, dy)) = rel {
                sink.send_fps_relative(dx, dy);
            }
            if let Some((x, y)) = abs {
                sink.send_absolute(x, y);
            }
            guard = lock.lock().unwrap();
        }
    }

    /// Push one captured relative mouse move through `WanPointerCoalescer` -> `pointer_by_fps`.
    pub fn push_relative(&self, dx: f32, dy: f32, rtt_us: u64) {
        let (lock, cvar) = &*self.state;
        let emit = {
            let mut st = lock.lock().unwrap();
            st.coalescer.set_rtt_us(rtt_us);
            let out = st.coalescer.push_relative(dx, dy, Instant::now());
            if out.is_none() && st.coalescer.has_pending() {
                cvar.notify_one();
            }
            out
        };
        if let Some((fdx, fdy)) = emit {
            self.sink.send_fps_relative(fdx, fdy);
        }
    }

    /// Push one desktop absolute pointer move through `WanPointerCoalescer` -> `Event::PointerTo`.
    pub fn push_absolute(&self, x: f32, y: f32, rtt_us: u64) {
        let (lock, cvar) = &*self.state;
        let emit = {
            let mut st = lock.lock().unwrap();
            st.coalescer.set_rtt_us(rtt_us);
            let out = st.coalescer.push_absolute(x, y, Instant::now());
            if out.is_none() && st.coalescer.has_pending() {
                cvar.notify_one();
            }
            out
        };
        if let Some((fx, fy)) = emit {
            self.sink.send_absolute(fx, fy);
        }
    }

    /// Immediately flush any buffered relative/absolute pointer motion (0 µs wait) ahead of a
    /// mouse button, key, scroll, text, or touch edge.
    pub fn flush_now(&self) {
        let (lock, _) = &*self.state;
        let (rel, abs) = {
            let mut st = lock.lock().unwrap();
            let now = Instant::now();
            (st.coalescer.flush_relative(now), st.coalescer.flush_absolute(now))
        };
        if let Some((dx, dy)) = rel {
            self.sink.send_fps_relative(dx, dy);
        }
        if let Some((x, y)) = abs {
            self.sink.send_absolute(x, y);
        }
    }

    /// Emit any buffered motion whose coalescing window has already elapsed.
    #[allow(dead_code)]
    pub fn poll_due(&self) {
        let (lock, _) = &*self.state;
        let (rel, abs) = {
            let mut st = lock.lock().unwrap();
            st.coalescer.poll_due(Instant::now())
        };
        if let Some((dx, dy)) = rel {
            self.sink.send_fps_relative(dx, dy);
        }
        if let Some((x, y)) = abs {
            self.sink.send_absolute(x, y);
        }
    }

    /// Stop and join the trailing-move flusher thread before closing the underlying client.
    pub fn stop(&self) {
        {
            let (lock, cvar) = &*self.state;
            lock.lock().unwrap().stopped = true;
            cvar.notify_one();
        }
        if let Some(t) = self.flusher.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl<S: PointerSink> Drop for PointerPipeline<S> {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[derive(Default)]
    struct MockSink {
        events: Mutex<Vec<(&'static str, f32, f32)>>,
    }

    impl PointerSink for MockSink {
        fn send_fps_relative(&self, dx: f32, dy: f32) {
            self.events.lock().unwrap().push(("fps", dx, dy));
        }

        fn send_absolute(&self, x: f32, y: f32) {
            self.events.lock().unwrap().push(("abs", x, y));
        }
    }

    #[test]
    fn sound_flags_unpack_red_and_start_bits() {
        assert_eq!(sound_flags_to_args(false, 0), (false, false));
        assert_eq!(sound_flags_to_args(true, 0), (true, false));
        assert_eq!(sound_flags_to_args(false, media::FLAG_START), (true, false));
        assert_eq!(sound_flags_to_args(false, media::FLAG_RED), (false, true));
        assert_eq!(
            sound_flags_to_args(false, media::FLAG_START | media::FLAG_RED),
            (true, true)
        );
    }

    #[test]
    fn wan_stats_packs_exact_eight_fields_in_order() {
        let ws = WanStats {
            repaired: 12,
            nack_repaired: 4,
            reorder_saved: 9,
            max_datagram_size: 1200,
            rtt_p95_us: 34_500,
            rtt_jitter_us: 3_200,
            freeze_ms_total: 48,
            estimated_bps: 42_000_000,
            ..WanStats::default()
        };
        assert_eq!(
            pack_wan_stats(&ws),
            [12, 4, 9, 1200, 34_500, 3_200, 48, 42_000_000]
        );
    }

    #[test]
    fn vsync_phase_converts_future_and_current_choreographer_timestamps() {
        let host_now = 1_000_000u64;
        // Case 1: Caller passes nextVsyncNanos already 12.3 ms in the future (60 Hz = 16667 us).
        let now_ns = 50_000_000_000i64;
        let next_ns = now_ns + 12_300_400;
        assert_eq!(
            compute_vsync_phase(next_ns, now_ns, 16_667, host_now),
            Some((host_now + 12_300, 16_667, VSYNC_MARGIN_US))
        );

        // Case 2: Caller passes raw Choreographer frameTimeNanos 1.2 ms in the past -> advances
        // by one 16667 us period to +15467 us.
        let past_ns = now_ns - 1_200_000;
        assert_eq!(
            compute_vsync_phase(past_ns, now_ns, 16_667, host_now),
            Some((host_now + 15_467, 16_667, VSYNC_MARGIN_US))
        );

        // Case 3: Unsynchronized clock (host_now == 0) or invalid period returns None.
        assert_eq!(compute_vsync_phase(next_ns, now_ns, 16_667, 0), None);
        assert_eq!(compute_vsync_phase(next_ns, now_ns, 0, host_now), None);
        assert_eq!(compute_vsync_phase(next_ns, now_ns, 500, host_now), None);
        assert_eq!(compute_vsync_phase(next_ns, now_ns, 200_000, host_now), None);
        // Way too far in the future (> 500 ms) rejected.
        assert_eq!(compute_vsync_phase(now_ns + 600_000_000, now_ns, 16_667, host_now), None);
    }

    #[test]
    fn gaming_mode_enables_wan_8bit_av1_downscale_and_restores_cleanly() {
        let base_display = Display {
            width: 2560,
            height: 1600,
            scale: 2.0,
            refresh: 120,
            placement: Placement::Mirror,
            hdr: false,
            headroom: 0.0,
        };
        let base_decoders = parse_modes("hevc444,hevc,hevc-8,av1,av1-8");
        let mut st = GamingSessionState::new(base_display, base_decoders.clone());

        // Enable Gaming Mode on WAN (30 ms RTT) with high-DPI tablet + 8-bit MediaCodec support:
        // expects 1080p short-side downscale (1728x1080), 35 Mbps cap (1080p120 WAN), AV1 8-bit
        // ahead of AV1 10-bit ahead of HEVC 8-bit ahead of HEVC 10-bit, and 4:4:4 removed!
        let on_msg = st.set_gaming_mode(true, 2560, 1600, 120, 0, 30_000, false, true);
        assert!(st.is_active());
        let Message::Configure { display, bitrate, decoders, adapt, gaming } = on_msg else {
            panic!("expected Configure");
        };
        assert_eq!(gaming, Some(true));
        assert_eq!(adapt, None);
        assert_eq!(bitrate, Some(35_000_000));
        let down = display.expect("expected 1080p downscale on WAN tablet");
        assert_eq!((down.width, down.height, down.refresh), (1728, 1080, 120));
        assert_eq!(down.placement, Placement::Mirror);
        assert_eq!(
            decoders.unwrap(),
            vec![
                Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 },
                Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
                Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 },
                Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
            ]
        );

        // Disable Gaming Mode: restores original 2560x1600 display, original decoders (including
        // hevc444), original bitrate limit (0 = host default), and gaming = false.
        let off_msg = st.set_gaming_mode(false, 2560, 1600, 120, 0, 30_000, false, true);
        assert!(!st.is_active());
        assert_eq!(
            off_msg,
            Message::Configure {
                display: Some(base_display),
                bitrate: Some(0),
                decoders: Some(base_decoders),
                adapt: None,
                gaming: Some(false),
            }
        );
    }

    #[test]
    fn gaming_mode_clamps_user_cap_and_skips_display_override_on_lan() {
        let base_display = Display {
            width: 1920,
            height: 1080,
            scale: 1.0,
            refresh: 60,
            placement: Placement::Extend,
            hdr: false,
            headroom: 0.0,
        };
        let base_decoders = parse_modes("av1,hevc");
        let mut st = GamingSessionState::new(base_display, base_decoders.clone());

        // LAN (2 ms RTT), user cap 20 Mbps, MediaCodec has no 8-bit decoder registered:
        // stays at 20 Mbps (never raised!), no display override, 10-bit AV1 first.
        let on_msg = st.set_gaming_mode(true, 1920, 1080, 60, 20_000_000, 2_000, false, false);
        assert_eq!(
            on_msg,
            Message::Configure {
                display: None,
                bitrate: Some(20_000_000),
                decoders: Some(vec![
                    Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
                    Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
                ]),
                adapt: None,
                gaming: Some(true),
            }
        );

        // Disabling when no downscale occurred does not trigger a display rebuild.
        let off_msg = st.set_gaming_mode(false, 1920, 1080, 60, 20_000_000, 2_000, false, false);
        assert_eq!(
            off_msg,
            Message::Configure {
                display: None,
                bitrate: Some(20_000_000),
                decoders: Some(base_decoders),
                adapt: None,
                gaming: Some(false),
            }
        );
    }

    #[test]
    fn pointer_pipeline_coalesces_flushes_immediately_on_edge_and_flushes_trailing_moves() {
        let sink = Arc::new(MockSink::default());
        let pipe = PointerPipeline::new(Arc::clone(&sink));

        // 32 ms WAN -> 4 ms coalescing window.
        pipe.push_relative(10.0, -5.0, 32_000);
        // First move emits immediately.
        assert_eq!(sink.events.lock().unwrap().as_slice(), &[("fps", 10.0, -5.0)]);

        // Subsequent moves inside the 4 ms window are buffered, then flushed with 0 us wait before
        // a mouse button or key event.
        pipe.push_relative(3.5, 1.5, 32_000);
        pipe.push_relative(2.5, -0.5, 32_000);
        assert_eq!(sink.events.lock().unwrap().len(), 1);

        pipe.flush_now();
        assert_eq!(
            sink.events.lock().unwrap().as_slice(),
            &[("fps", 10.0, -5.0), ("fps", 6.0, 1.0)]
        );

        // Trailing move without click is automatically flushed by the parked Condvar worker once
        // the 4 ms deadline elapses.
        pipe.push_relative(-4.0, 2.0, 32_000);
        assert_eq!(sink.events.lock().unwrap().len(), 2);

        let deadline = Instant::now() + Duration::from_millis(100);
        while sink.events.lock().unwrap().len() < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            sink.events.lock().unwrap().as_slice(),
            &[("fps", 10.0, -5.0), ("fps", 6.0, 1.0), ("fps", -4.0, 2.0)]
        );

        pipe.stop();
    }

    #[test]
    fn parse_placement_and_manual_configure_update_gaming_baseline() {
        assert_eq!(parse_placement(0), Placement::Extend);
        assert_eq!(parse_placement(1), Placement::Main);
        assert_eq!(parse_placement(2), Placement::Only);
        assert_eq!(parse_placement(3), Placement::Mirror);

        let initial = Display {
            width: 1920,
            height: 1080,
            scale: 1.0,
            refresh: 60,
            placement: Placement::Mirror,
            hdr: false,
            headroom: 0.0,
        };
        let mut st = GamingSessionState::new(initial, parse_modes("av1,av1-8,hevc,hevc-8"));
        let rotated = Display {
            width: 1080,
            height: 2400,
            scale: 2.5,
            refresh: 120,
            placement: Placement::Extend,
            hdr: false,
            headroom: 0.0,
        };
        let hevc_only = parse_modes("hevc,hevc-8");
        st.on_manual_configure(Some(&rotated), Some(&hevc_only));

        // Enabling gaming mode now uses the updated baseline (hevc-only, 1080x2400@120).
        let on_msg = st.set_gaming_mode(true, 0, 0, 0, 0, 25_000, false, true);
        let Message::Configure { display, decoders, bitrate, gaming, .. } = on_msg else {
            panic!("expected Configure");
        };
        assert_eq!(gaming, Some(true));
        assert_eq!(display, None); // 1080 short side is <= 1080 -> no downscale
        assert_eq!(bitrate, Some(50_000_000)); // 2.592 MP @ 120 Hz -> 50 Mbps WAN tier
        assert_eq!(
            decoders.unwrap(),
            vec![
                Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 },
                Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
            ]
        );

        // HDR active keeps 10-bit ahead of 8-bit.
        let hdr_msg = st.set_gaming_mode(true, 0, 0, 0, 0, 25_000, true, true);
        let Message::Configure { decoders: hdr_decoders, .. } = hdr_msg else {
            panic!("expected Configure");
        };
        assert_eq!(
            hdr_decoders.unwrap(),
            vec![
                Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
                Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 },
            ]
        );
    }

    #[test]
    fn pointer_pipeline_absolute_immediate_on_lan_and_coalesced_on_wan() {
        let sink = Arc::new(MockSink::default());
        let pipe = PointerPipeline::new(Arc::clone(&sink));

        // LAN (< 8 ms): immediate emission + exact repeat deduplication.
        pipe.push_absolute(0.25, 0.5, 2_000);
        pipe.push_absolute(0.25, 0.5, 2_000);
        pipe.push_absolute(0.30, 0.5, 2_000);
        assert_eq!(
            sink.events.lock().unwrap().as_slice(),
            &[("abs", 0.25, 0.5), ("abs", 0.30, 0.5)]
        );

        // WAN (30 ms -> 4 ms window): coalesces to newest coordinate and flushes on edge.
        pipe.push_absolute(0.40, 0.5, 30_000);
        pipe.push_absolute(0.50, 0.5, 30_000);
        pipe.push_absolute(0.60, 0.5, 30_000);
        pipe.flush_now();
        let events = sink.events.lock().unwrap();
        assert_eq!(events.last(), Some(&("abs", 0.60, 0.5)));
        drop(events);
        pipe.stop();
    }

    #[test]
    fn pointer_pipeline_relative_immediate_on_lan() {
        let sink = Arc::new(MockSink::default());
        let pipe = PointerPipeline::new(Arc::clone(&sink));

        // LAN (< 8 ms): 0 us immediate emission for every relative move in hardware order.
        pipe.push_relative(1.5, -0.5, 300);
        pipe.push_relative(2.0, 1.0, 300);
        pipe.push_relative(-0.5, 0.25, 7_999);
        assert_eq!(
            sink.events.lock().unwrap().as_slice(),
            &[("fps", 1.5, -0.5), ("fps", 2.0, 1.0), ("fps", -0.5, 0.25)]
        );
        pipe.stop();
    }
}
