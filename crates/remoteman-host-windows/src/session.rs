//! What the host does for a client: the monitor brought to its size, the picture out, its input
//! in, the cursor apart if it asks. The connection itself is the shared core's. Built like the
//! Linux agent's session, with less: no second display, no unlocking, and the
//! display is the driver's one monitor brought to the device's size, not a monitor of its own.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use remoteman_core::host::{Accept, ClickSample, ClientInfo, HostHandler, InputBackend, InputStamp, Link};
use remoteman_core::media::{BLOB_CLIPBOARD, BLOB_FILE, CLIPBOARD_LIMIT, ClipboardHeader, VsyncDatagram};
use remoteman_core::{BlobEvent, Button, Chroma, Codec, Display, Event, Message, Mode, Packet, Placement, Side};

use crate::clipboard::Clipboard;
use crate::control::{Allowed, Now};
use crate::files::Files;
use crate::hid;
use crate::sound::{self, Microphone, Speaker};

use crate::cursor::{ClickProbe, Cursor};
use crate::display::{self, Area, Fit, Place, Screen};
use crate::encode;
use crate::input::Injector;
use crate::input_timing::{Timing, measure};
use crate::pipeline::{self, Pipeline};

/// The lowest and highest bitrate a client may ask for, in bits a second. A client's ceiling
/// is the rate the picture starts at, and the network's rate follows below it. 500 Mbit/s, as
/// the Mac viewer and Linux host allow. With the rate buffer of 60 Hz's frame, a high ceiling is
/// what lets a picture that changes all over (a window opening) come out sharp at 240 Hz.
const BITRATE: std::ops::RangeInclusive<u32> = 1_000_000..=500_000_000;

/// A client being served.
struct Live {
    mixer: remoteman_core::host::OutputMixer,
    pipeline: Pipeline,
    monitor: u32,
    /// An in-place resize keeps the negotiated source and stream rates. If the monitor
    /// didn't give us the requested rate, negotiate it again at the new size.
    resize_refresh: Option<u32>,
    /// Actual refresh rate the captured monitor runs at.
    source_fps: u32,
    /// Whether this picture was opened with `--fast-display` pacing enabled.
    fast_display: bool,
    /// Avoid repeating display restarts if VDD could not offer a faster refresh rate.
    fast_attempted: bool,
    /// What the client asked for, to start the picture afresh from when it changes its mind.
    link: Link,
    screen: Display,
    decoders: Vec<Mode>,
    cursor_apart: bool,
    /// The modes the picture was chosen from: the client's and this host's in common. (Which
    /// of them it became is the encoder's doing, and not always the first.)
    common: Vec<Mode>,
    /// The most the picture may use, as the client last said (0: this host's own figure).
    ceiling: u32,
    /// The client's name, for what the owner is shown.
    name: String,
    /// Files being received.
    files: Files,
    /// The clipboard shared with the client, while it is.
    clipboard: Option<Clipboard>,
    /// Highest clipboard sequence number accepted from the client (drops stale out-of-order blobs).
    clipboard_seq: Option<u32>,
    /// What the client copied, on its way in: its seq, type and the content so far.
    copied: BTreeMap<u32, (u32, String, Vec<u8>)>,
    /// What the picture is encoded as: a second display's picture is the same.
    mode: Mode,
    /// The client's second picture, while it has one.
    second: Option<Second>,
    /// HDR switched on for the client's monitor, put back as it was when this goes (held for
    /// that alone).
    _hdr: Option<crate::hdr::Switched>,
}

struct Second {
    pipeline: Pipeline,
    screen: Display,
    side: Side,
}

struct DisplayInput {
    injector: Injector,
    cursor: Option<Cursor>,
}

struct Devices {
    primary: DisplayInput,
    second: Option<DisplayInput>,
    target: u8,
    click_probe: Option<ClickProbe>,
    link: Link,
}

/// One recorder per connection, including across picture restarts.
#[derive(Default)]
struct Inputs {
    timing: Timing,
    hid: Option<crate::hid::Backend>,
    desktop: Option<hid::Desktop>,
    devices: Option<Devices>,
    retired: Option<crate::desk::RetiredDesktop>,
}

/// The normal handler owns the devices directly. With a worker, only display
/// changes and teardown need the handler to touch them, at a core barrier.
/// Picture, sound, camera and file callbacks never take this lock.
enum InputPath {
    Local(Box<Inputs>),
    Shared(Arc<Mutex<Inputs>>),
}

impl InputPath {
    fn with<T>(&mut self, f: impl FnOnce(&mut Inputs) -> T) -> T {
        match self {
            Self::Local(state) => f(state),
            // After a worker panic the handler must still release held inputs.
            Self::Shared(state) => f(&mut state.lock().unwrap_or_else(|e| e.into_inner())),
        }
    }

    fn worker(&mut self) -> InputWorker {
        // Never retarget a handle held by an earlier connection.
        let state = Arc::new(Mutex::new(self.with(std::mem::take)));
        *self = Self::Shared(state.clone());
        InputWorker { input: Self::Shared(state), creator: std::thread::current().id() }
    }

    fn devices<T>(&mut self, f: impl FnOnce(&mut Devices) -> T) -> T {
        self.with(|s| f(s.devices.as_mut().expect("a running picture has input devices")))
    }
}

struct InputWorker {
    input: InputPath,
    creator: std::thread::ThreadId,
}

impl Drop for InputWorker {
    fn drop(&mut self) {
        self.input.with(Inputs::revoke_hid);
        // A failed spawn drops the closure on the handler itself. That thread
        // is still in use and must keep its own desktop binding.
        if std::thread::current().id() != self.creator {
            self.input.with(|s| s.retired = crate::desk::retire_worker());
        }
    }
}

fn input_to<'a>(primary: &'a mut Injector, second: Option<&'a mut Injector>, target: u8, event: &Event) -> &'a mut Injector {
    let Some(second) = second else { return primary };
    let on_second = match event {
        // A button is global to the desktop. Its release may arrive on another display.
        Event::Button { button, .. } => !primary.holds_button(*button) && (target == 1 || second.holds_button(*button)),
        Event::PointerTo { .. } | Event::ButtonAt { .. } | Event::PointerBy { .. } | Event::Scroll { .. } | Event::Touch { .. } => target == 1,
        _ => false,
    };
    let (device, other) = if on_second { (second, primary) } else { (primary, second) };
    // A positioned release needs the destination's coordinate system even
    // if the drag started on the other display. Move only this button.
    if let Event::ButtonAt { button, .. } = event {
        device.take_button_from(other, *button);
    }
    if matches!(event, Event::PointerTo { .. } | Event::ButtonAt { .. }) {
        other.clear_relative_remainder();
    }
    if matches!(event, Event::PointerTo { .. } | Event::ButtonAt { .. } | Event::PointerBy { .. } | Event::Button { .. }) {
        device.take_absolute_from(other);
    }
    device
}

/// Give the device's own monitor a faster mode than the device asked for (`fast_refresh`), and
/// cap the stream at the device's rate. Windows composes the monitor at its mode's rate, and a
/// game that draws slower than that has its frames put on that grid: 100 a second on a 144 Hz
/// monitor come 7, 7 and 14 ms apart before anything is encoded. On a 240 Hz grid they come
/// within 4.2 ms of when they were drawn, which a viewer that varies its refresh (or paces by
/// the capture time) then shows as drawn. The driver hands over a frame only when something
/// changed, so a still desktop costs nothing more. Off until measured on a PC (`--fast-display`).
pub static FAST_DISPLAY: AtomicBool = AtomicBool::new(false);
static FAST_DISPLAY_EXPLICIT: AtomicBool = AtomicBool::new(false);

/// Record an explicit `--fast-display yes|no` CLI override so gaming auto-enable respects `--fast-display no`.
pub fn set_fast_display_override(on: bool) {
    FAST_DISPLAY.store(on, Ordering::Relaxed);
    FAST_DISPLAY_EXPLICIT.store(true, Ordering::Relaxed);
}

fn fast_display_policy(flag: bool, explicit: bool, gaming: bool, vdd_supports: bool) -> bool {
    if explicit {
        flag
    } else {
        flag || (gaming && vdd_supports)
    }
}

fn fast_display_for(gaming: bool, vdd_supports: bool) -> bool {
    fast_display_policy(
        FAST_DISPLAY.load(Ordering::Relaxed),
        FAST_DISPLAY_EXPLICIT.load(Ordering::Relaxed),
        gaming,
        vdd_supports,
    )
}

/// The fastest multiple of the rate asked for that is at most 240 Hz: 60 becomes 240, 90 180,
/// 120 240, and 144 stays 144. A multiple, so that each frame the stream sends at the device's
/// rate is one the monitor showed on the stream's own beat.
pub fn fast_refresh(asked: u32) -> u32 {
    let asked = asked.clamp(1, 240);
    asked * (240 / asked)
}

fn change_fast_refresh(wanted: bool, attempted: bool, active: bool, asked: u32, source_fps: u32) -> bool {
    if wanted {
        !attempted && !active && fast_refresh(asked) > source_fps
    } else {
        active
    }
}

fn valid_size(screen: Display) -> bool {
    [screen.width, screen.height].into_iter().all(|n| n % 2 == 0 && (64..=8192).contains(&n))
}

fn resolution_changed(old: Display, new: Display) -> bool {
    old.placement == new.placement && (old.width, old.height) != (new.width, new.height)
}

fn size_only(old: Display, new: Display) -> bool {
    let resized = Display { width: new.width, height: new.height, ..old };
    valid_size(new) && new.placement != Placement::Mirror && old != resized && resized == new
}

pub struct Host {
    input: InputPath,
    screen: Screen,
    bitrate: u32,
    fit: Fit,
    allowed: Allowed,
    /// The client wants the clipboard shared (kept across a restart of the picture).
    clipboard_wanted: bool,
    /// Counts what was copied here and sent, for the client to tell new from stale.
    copies: Arc<AtomicU32>,
    /// The desktop's sound going to the client.
    sound: Option<Speaker>,
    /// The client's microphone, played into a virtual device, and its packets so far: how
    /// many came, how many were missing in between, and the last one's number.
    microphone: Option<Microphone>,
    mic_count: (u32, u32, Option<u32>),
    /// The device's camera, as a camera on this PC.
    camera: crate::camera::Feed,
    live: Option<Live>,
    /// The PC was locked when this client came and was unlocked with its password: it is
    /// locked again when the client goes.
    unlocked_for_client: bool,
    /// Wrong passwords for unlocking in a row, and until when no more are taken.
    wrong: (u32, Option<std::time::Instant>),
    /// The PC is kept awake while a device is connected (`awake.rs`).
    awake: Option<crate::awake::Awake>,
    /// The PC's speakers are switched to Steam's while the device listens (`speakers.rs`).
    switched: Option<crate::speakers::Switched>,
    /// Interactive gaming mode hint for the current client (`Message::Configure { gaming }`).
    gaming: bool,
    /// Latest measured path RTT in microseconds for the current client.
    rtt_us: u64,
    /// Latest client display Vsync phase for capture-phase locking.
    vsync_phase: Option<VsyncDatagram>,
}

/// How many wrong passwords in a row before none are taken for a while (Windows' own limit on
/// wrong tries counts them too), and for how long.
const WRONG_TRIES: u32 = 5;
const WRONG_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

impl Host {
    pub fn new(screen: Screen, bitrate: u32, fit: Fit, allowed: Allowed) -> Self {
        // The tagged timing format measures SendInput. HID has no per-event
        // tag, so only the consent window can measure its actual delivery.
        let timing = if hid::supervised() { Timing::default() } else { Timing::from_env() };
        let input = InputPath::Local(Box::new(Inputs { timing, ..Default::default() }));
        Self { input, screen, bitrate, fit, allowed, clipboard_wanted: false, copies: Arc::default(), sound: None, microphone: None, mic_count: (0, 0, None), camera: Default::default(), live: None, unlocked_for_client: false, wrong: (0, None), awake: None, switched: None, gaming: false, rtt_us: 0, vsync_phase: None }
    }

    /// A device has come to a locked PC (or one at its sign-in screen), which Windows shows on
    /// the PC's main screen only. As on the other hosts (docs/PROTOCOL.md, "A locked host"):
    /// the device is asked for the password (or PIN) of the PC's user, and with it the host
    /// types it into Windows' lock screen, as its owner would. `Err` is what the device is
    /// told; one that starts "locked: " invites it to try again with the password.
    fn unlock_for(&mut self, client: &ClientInfo) -> Result<(), String> {
        if !crate::desk::locked() {
            return Ok(());
        }
        if !crate::desk::is_system() {
            return Err("this computer is locked, and this host can't unlock it (it wasn't started by its service)".into());
        }
        // A device that keeps guessing is kept waiting.
        if let Some(until) = self.wrong.1.filter(|until| *until > std::time::Instant::now()) {
            let minutes = (until - std::time::Instant::now()).as_secs() / 60 + 1;
            return Err(format!("this computer is locked, and after too many wrong passwords it takes no more for {minutes} min"));
        }
        let user = crate::desk::user_name().map_or_else(|| "its user".to_string(), |u| u.to_string());
        let Some(password) = client.unlock.as_deref().filter(|p| !p.is_empty()) else {
            tracing::info!(device = client.name, "this computer is locked: the device is asked for the password");
            return Err(format!("locked: This computer is locked. Enter the password or PIN of {user} on it."));
        };
        match crate::desk::unlock_with(password) {
            Ok(true) => {
                self.wrong = (0, None);
                self.unlocked_for_client = true;
                tracing::info!(device = client.name, "this computer was locked: unlocked for a paired device; it locks again when the device leaves");
                Ok(())
            }
            Ok(false) => {
                self.wrong.0 += 1;
                tracing::warn!(device = client.name, tries = self.wrong.0, "a wrong password for unlocking this computer");
                if self.wrong.0 >= WRONG_TRIES {
                    self.wrong = (0, Some(std::time::Instant::now() + WRONG_WAIT));
                }
                Err("locked: That password is not right.".into())
            }
            Err(e) => Err(format!("this computer is locked and couldn't be unlocked: {e:#}")),
        }
    }

    /// What the picture is encoded at when the client's ceiling is `ceiling`.
    fn rate(&self, ceiling: u32) -> u32 {
        if ceiling == 0 { self.bitrate } else { ceiling.clamp(*BITRATE.start(), *BITRATE.end()) }
    }

    /// The modes this host encodes among those the client decodes, the client's favourite first.
    fn common(decoders: &[Mode]) -> Vec<Mode> {
        decoders.iter().copied().filter(|m| encode::MODES.contains(m)).collect()
    }

    /// Whether HDR should be engaged for this picture: requires the client to ask for HDR,
    /// the host owner to allow it, and at least one common 10-bit mode (HDR10 is never 8-bit).
    fn hdr_wanted(screen_hdr: bool, allowed_hdr: bool, modes: &[Mode]) -> bool {
        screen_hdr && allowed_hdr && modes.iter().any(|m| m.depth == 10)
    }

    /// Bring the monitor to the client's display and start its picture. `held`: nothing is
    /// sent until the pipeline is released (see [`Self::restart`]).
    fn start(&mut self, name: String, screen: Display, decoders: Vec<Mode>, cursor_apart: bool, ceiling: u32, link: Link, held: bool) -> Result<Accept, String> {
        let modes = Self::common(&decoders);
        if modes.is_empty() {
            return Err("no video mode in common".into());
        }
        if !valid_size(screen) {
            return Err("display sizes must be even, from 64 to 8192".into());
        }
        // The client's scale (how large the desktop is drawn) is given to the device's monitor
        // as Windows' scale once it is on the desktop (`dpi.rs`).
        let want = display::Mode { width: screen.width, height: screen.height, refresh: screen.refresh.clamp(1, 240) };
        // A device that asks to mirror is shown the monitor as it is, no faster than it asked.
        // Not on a PC with screens of its own: the driver's monitor isn't one of them, so there
        // is nothing there to mirror yet, and the device gets an extra display instead.
        let mirror = screen.placement == Placement::Mirror;
        // On a PC with screens of its own that is its main screen as it is, taken as the desktop
        // shows it (`mirror.rs`); nothing is added to the desktop, moved on it or switched.
        let real = mirror && self.screen.pc();
        if self.screen.only_mirrors() && !real {
            return Err("this host only mirrors the PC's screen".into());
        }
        // Otherwise a monitor of its own where the driver has one to give, else the driver's
        // one monitor at the device's size.
        let place = match screen.placement {
            Placement::Main => Place::Main,
            Placement::Only => Place::Only,
            _ => Place::Beside,
        };
        let vdd_fast = !mirror && self.fit != Fit::Keep && self.allowed.own_monitor.load(Ordering::Relaxed);
        let fast = fast_display_for(self.gaming, vdd_fast) && !mirror;
        let given = if fast { display::Mode { refresh: fast_refresh(want.refresh), ..want } } else { want };
        if given != want {
            tracing::info!(asked = want.refresh, monitor = given.refresh, gaming = self.gaming, "the device's monitor runs faster than the stream (fast-display)");
        }
        let own = if mirror || self.fit == Fit::Keep { None } else { self.screen.give(given, place).inspect_err(|e| tracing::warn!("couldn't give the device a monitor of its own: {e:#}")).ok().flatten() };
        // The PC's screen that is mirrored: its Windows name, mode and place. (A device's monitor
        // from an earlier picture is given back first; on a first connect there is none.)
        let mirrored = if real {
            self.screen.release_given();
            let found = self.screen.mirror_output().map_err(|e| format!("{e:#}"))?;
            tracing::info!(screen = found.0, width = found.1.width, height = found.1.height, refresh = found.1.refresh, left = found.2.left, top = found.2.top, "the device mirrors the PC's main screen as it is");
            Some(found)
        } else {
            None
        };
        self.screen.set_mirrored(real);
        let (got, at) = match &mirrored {
            Some((_, mode, at)) => (*mode, *at),
            None => {
                let mode = match own {
                    Some(mode) => Ok(mode),
                    None => self.screen.fit(want, if mirror { Fit::Keep } else { self.fit }),
                };
                mode.and_then(|got| self.screen.now().map(|(_, area)| (got, area))).map_err(|e| {
                    // The layout may already have changed, but there is no live session to restore it yet.
                    self.screen.release();
                    format!("{e:#}")
                })?
            }
        };
        // The output the picture, the pointer and the input are of.
        let output = mirrored.as_ref().map_or_else(|| self.screen.device().to_owned(), |m| m.0.clone());
        // A display that asked for HDR: the monitor shows it (if the encoder can say so and the
        // client offered a 10-bit mode), and its picture is BT.2020 PQ. A mirrored monitor is left
        // as its owner has it.
        let hdr_wanted = Self::hdr_wanted(screen.hdr, self.allowed.hdr.load(Ordering::Relaxed), &modes);
        // A device's own monitor is brought to what the device asked, either way (a host stopped
        // in the middle of a session may have left it in HDR), and left with HDR off; the PC's
        // own monitor, used when there is no monitor to give, is switched only for a device
        // that asked, and put back as it was.
        let hdr = match (mirror, own.is_some()) {
            (true, _) => None,
            (false, true) => crate::hdr::Switched::to(self.screen.device(), hdr_wanted, Some(false)),
            (false, false) if hdr_wanted => crate::hdr::Switched::to(self.screen.device(), true, None),
            _ => None,
        };
        if hdr.is_some() {
            // Windows takes a moment to give the monitor its wide surface.
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
        // The device's own monitor gets the Windows scale the device asked for (never a PC screen).
        if !mirror && mirrored.is_none() {
            crate::dpi::apply(self.screen.device(), screen.scale);
        }
        let sdr_white = crate::hdr::sdr_white(&output);
        let area = Arc::new(Mutex::new(at));
        // A client that doesn't draw the pointer gets it drawn into the picture.
        let drawn = Arc::new(crate::cursor::Drawn::default());
        // The stream no faster than the device asked: for a mirror, and for a monitor that runs
        // faster on purpose (`FAST_DISPLAY`); its own rate goes to the pipeline as `source_fps`.
        let refresh = if mirror || (fast && own.is_some()) { got.refresh.min(want.refresh) } else { got.refresh }.clamp(1, 240);
        let (device, shared) = (output.clone(), area.clone());
        let monitor = self.screen.monitor();
        let settings = pipeline::Settings {
            driver: self.screen.driver(),
            duplicate: mirrored.as_ref().map(|m| m.0.clone()),
            only_output: (screen.placement == Placement::Only).then(|| output.clone()),
            monitor,
            modes: modes.clone(),
            fps: refresh,
            source_fps: got.refresh,
            bitrate: self.rate(ceiling),
            nudge_at: (at.left, at.top),
            expect: Some((at.width, at.height)),
            held,
            status: true,
            hdr: hdr_wanted,
            pointer: (!cursor_apart).then(|| drawn.clone()),
            sdr_white,
            gaming: self.gaming,
            rtt_us: self.rtt_us,
            vsync_phase: self.vsync_phase,
            // The monitor changed under the stream: input and the cursor follow it.
            resized: Box::new(move |width, height| {
                let now = display::current(&device).map(|(_, a)| a).unwrap_or(Area { width, height, ..*shared.lock().unwrap() });
                *shared.lock().unwrap() = now;
            }),
        };
        let (pipeline, started) = match Pipeline::start(settings, link.clone()) {
            Ok(p) => p,
            Err(e) => {
                // HDR back while the monitor is still on the desktop.
                drop(hdr);
                self.screen.release();
                return Err(format!("{e:#}"));
            }
        };
        // The picture is what the driver's channel holds, whatever Windows said of the mode.
        {
            let mut a = area.lock().unwrap();
            (a.width, a.height) = (started.width, started.height);
        }
        let cursor = Cursor::start(cursor_apart.then(|| link.clone()), area.clone(), (!cursor_apart).then(|| drawn.clone()), (!started.desktop_copy).then_some(monitor)).inspect_err(|e| tracing::warn!("couldn't start following the cursor: {e}")).ok();
        if !cursor_apart {
            tracing::info!("this client doesn't draw the pointer: it is drawn into the picture");
        }
        let rumble_link = link.clone();
        let click_probe = (cursor_apart && !hid::supervised()).then(|| ClickProbe::new(area.clone()));
        let injector = Injector::with_rumble(
            area,
            Some(Arc::new(move |pad, large, small| rumble_link.rumble(pad, large, small))),
        );
        let wanted_refresh = if own.is_some() { given.refresh } else { want.refresh };
        let refresh = started.fps;
        let resize_refresh = (!started.desktop_copy && got.refresh == wanted_refresh).then_some(got.refresh);
        self.input.with(|s| s.devices = Some(Devices {
            primary: DisplayInput { injector, cursor }, second: None, target: 0, click_probe, link: link.clone(),
        }));
        self.live = Some(Live { mixer: Default::default(), pipeline, monitor, resize_refresh, source_fps: got.refresh, fast_display: fast && own.is_some() && got.refresh > want.refresh, fast_attempted: fast, link, screen, decoders, cursor_apart, common: modes, ceiling, name: name.clone(), files: Files::default(), clipboard: None, clipboard_seq: None, copied: BTreeMap::new(), mode: started.mode, second: None, _hdr: hdr });
        // A new picture shares the clipboard anew.
        self.share_clipboard(self.clipboard_wanted);
        {
            let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let mut now = self.allowed.now.lock().unwrap();
            // A new picture for the same client keeps the time it came.
            let since = now.as_ref().filter(|n| n.name == name).map_or(since, |n| n.since);
            let mode = started.mode;
            let picture = format!("{} {}-bit{}{}", if mode.codec == Codec::Av1 { "AV1" } else { "HEVC" }, mode.depth, if mode.chroma == Chroma::C444 { " 4:4:4" } else { "" }, if started.hdr.is_some() { " HDR" } else { "" });
            // (Every placement but `mirror` is, for now, the one monitor at the device's size.)
            *now = Some(Now { name, since, width: started.width, height: started.height, refresh, placement: match (mirror, own.is_some(), place) {
                (true, ..) => "mirror",
                (_, true, Place::Beside) => "extend",
                (_, true, Place::Main) => "main",
                // (Without a monitor of its own the device has the one monitor, resized.)
                _ => "only",
            }, picture, sound: self.sound.is_some() });
        }
        if let Some((white, peak)) = started.hdr {
            tracing::info!(sdr_white = white, peak, "the picture is HDR: BT.2020 PQ");
        }
        Ok(started.accept())
    }

    /// Stop the picture, let go of the client's keys, and put the monitor back.
    fn stop(&mut self) -> Option<Live> {
        let mut l = self.live.take()?;
        let mut devices = self.input.with(|s| s.devices.take()).expect("live input devices");
        // The second display goes with the first.
        if let Some(mut second) = devices.second.take() {
            second.injector.release_all();
            drop(second);
            drop(l.second.take());
            self.screen.take_second();
        }
        devices.primary.injector.release_all();
        drop(devices);
        if l.clipboard.take().is_some() {
            tracing::info!("the clipboard is no longer shared with the device");
        }
        Some(l)
    }

    /// Give the client a second display beside everything else, or take it away. It gets a
    /// monitor of its own (the driver's third) and a picture of its own in the codec of the
    /// first, with the pointer drawn into it, as the protocol asks.
    fn second_display(&mut self, on: bool, display: Option<Display>, side: Side) {
        if hid::lab() { return; }
        let Some(l) = self.live.as_mut() else { return };
        let mut pressed = None;
        if let Some(second) = l.second.take() {
            let (mut device, target) = self.input.devices(|d| {
                let mut second = d.second.take().expect("second display input");
                d.primary.injector.take_absolute_from(&mut second.injector);
                // Keep the missing destination until the next Display
                // record, so delayed input cannot land on the primary.
                let target = if hid::desktop_enabled() { d.target } else { std::mem::take(&mut d.target) };
                (second, target)
            });
            if on && side == second.side && display.is_some_and(|screen| resolution_changed(second.screen, screen)) {
                pressed = Some((device.injector.take_pressed(), target));
            }
            device.injector.release_all();
            drop(device);
            drop(second);
            self.screen.take_second();
        }
        let (true, Some(screen)) = (on, display) else { return };
        let link = l.link.clone();
        let gone = |why: String| {
            tracing::warn!("no second display for the device: {why}");
            link.send_message(Message::Display { index: 1, on: false, display: None, side: Default::default(), message: why })
        };
        if self.screen.mirrored() {
            return gone("no second display while the device mirrors the PC's screen".into());
        }
        if !valid_size(screen) {
            return gone("display sizes must be even, from 64 to 8192".into());
        }
        let want = display::Mode { width: screen.width, height: screen.height, refresh: screen.refresh.clamp(1, 240) };
        let (mode, at, monitor) = match self.screen.give_second(want, side) {
            Ok(got) => got,
            Err(e) => return gone(format!("{e:#}")),
        };
        let refresh = mode.refresh.clamp(1, 240);
        let second = l.link.second();
        // Said before its first frame can be sent.
        if !second.restart(Accept { mode: l.mode, width: mode.width, height: mode.height, refresh, colour: "bt709".into(), sdr_white: 0, peak: 0 }) {
            self.screen.take_second();
            return;
        }
        let area = Arc::new(Mutex::new(at));
        let drawn = Arc::new(crate::cursor::Drawn::default());
        let settings = pipeline::Settings {
            driver: self.screen.driver(),
            monitor,
            duplicate: None,
            only_output: None,
            modes: vec![l.mode],
            fps: refresh,
            source_fps: refresh,
            bitrate: self.bitrate.min(40_000_000),
            nudge_at: (at.left, at.top),
            expect: Some((at.width, at.height)),
            held: false,
            status: false,
            hdr: false,
            // The protocol has no cursor channel for a second display: it is drawn in.
            pointer: Some(drawn.clone()),
            sdr_white: crate::hdr::USUAL_SDR_WHITE,
            gaming: self.gaming,
            rtt_us: self.rtt_us,
            vsync_phase: None,
            resized: Box::new(|_, _| {}),
        };
        match Pipeline::start(settings, second) {
            Ok((pipeline, _)) => {
                let cursor = Cursor::start(None, area.clone(), Some(drawn), Some(monitor)).inspect_err(|e| tracing::warn!("couldn't follow the cursor for the second display: {e}")).ok();
                let mut injector = Injector::new(area);
                self.input.devices(|d| {
                    if let Some((mut pressed, target)) = pressed {
                        injector.move_pressed_from(&mut pressed);
                        d.target = target;
                    }
                    d.second = Some(DisplayInput { injector, cursor });
                });
                l.second = Some(Second { pipeline, screen, side });
            }
            Err(e) => {
                self.screen.take_second();
                gone(format!("{e:#}"))
            }
        }
    }

    /// Share the clipboard with the client, both ways, or stop. Only where the computer's
    /// owner allowed it.
    fn share_clipboard(&mut self, on: bool) {
        let allowed = self.allowed.clipboard.load(Ordering::Relaxed);
        let Some(l) = self.live.as_mut() else { return };
        if l.clipboard.take().is_some() {
            tracing::info!("the clipboard is no longer shared with the device");
        }
        if on && !allowed {
            tracing::info!("the device asked to share the clipboard, which isn't allowed here");
        }
        if !on || !allowed {
            return;
        }
        match Clipboard::start(l.link.clone(), self.allowed.clipboard.clone(), self.copies.clone()) {
            Ok(clipboard) => {
                l.clipboard = Some(clipboard);
                tracing::info!("the clipboard is shared with the device");
            }
            Err(e) => tracing::warn!("couldn't share the clipboard: {e:#}"),
        }
    }

    /// A clipboard blob from the client: what was copied on the device becomes what the
    /// desktop pastes: text, or a picture as a PNG.
    fn copied(&mut self, event: &BlobEvent) {
        let Some(l) = self.live.as_mut() else { return };
        if crate::desk::locked() {
            l.copied.clear();
            return;
        }
        match event {
            BlobEvent::Open { id, header, .. } => {
                let Ok(h) = serde_json::from_str::<ClipboardHeader>(header) else { return };
                if l.clipboard_seq.is_some_and(|last| h.seq < last) {
                    return;
                }
                if l.clipboard.is_some() && h.size <= CLIPBOARD_LIMIT && l.copied.len() < 8 {
                    l.copied.insert(*id, (h.seq, h.mime, Vec::with_capacity(h.size as usize)));
                }
            }
            BlobEvent::Data { id, bytes } => {
                let over = l.copied.get_mut(id).is_some_and(|c| {
                    c.2.extend_from_slice(bytes);
                    c.2.len() as u64 > CLIPBOARD_LIMIT
                });
                if over {
                    l.copied.remove(id);
                }
            }
            BlobEvent::Close { id, complete } => {
                let (Some((seq, mime, bytes)), Some(clipboard), true) = (l.copied.remove(id), l.clipboard.as_ref(), *complete) else { return };
                if l.clipboard_seq.is_some_and(|last| seq < last) {
                    return;
                }
                let mime = if mime.starts_with("text/plain") {
                    crate::clipboard::TEXT
                } else if mime == crate::clipboard::PNG {
                    crate::clipboard::PNG
                } else {
                    return tracing::info!(kind = mime, "the device copied something this host doesn't take (text and PNG only)");
                };
                l.clipboard_seq = Some(seq);
                clipboard.offer(crate::clipboard::Copied { mime, bytes });
            }
        }
    }

    /// Send the desktop's sound to the client, or stop. `channels` is the most the client plays
    /// (0 or 2 for stereo, 6 for 5.1, 8 for 7.1).
    fn send_sound(&mut self, on: bool, channels: u8) {
        self.sound = None;
        self.switched = None;
        let (Some(l), true) = (self.live.as_ref(), on) else { return };
        // The PC's own speakers go quiet while the device listens (if the owner allows it and
        // Steam's speakers exist); the sound is then recorded from those.
        if self.allowed.speakers_follow.load(Ordering::Relaxed) {
            self.switched = crate::speakers::Switched::engage();
        }
        match Speaker::start(l.link.clone(), usize::from(channels.max(2))) {
            Ok(speaker) => {
                l.link.send_message(sound::format_message(speaker.layout()));
                self.sound = Some(speaker);
            }
            Err(e) => {
                self.switched = None;
                tracing::warn!("couldn't send the desktop's sound: {e:#}");
            }
        }
    }

    /// Play the client's microphone into the virtual device, or stop.
    fn take_microphone(&mut self, on: bool) {
        if self.microphone.take().is_some() {
            let (packets, missing, _) = std::mem::replace(&mut self.mic_count, (0, 0, None));
            tracing::info!(packets, missing, "the device's microphone: packets that came and that were lost on the way");
        }
        if self.live.is_none() || !on {
            return;
        }
        match Microphone::start() {
            Ok(microphone) => self.microphone = Some(microphone),
            Err(e) => tracing::warn!("couldn't take the device's microphone: {e:#}"),
        }
    }

    /// The client changed what it wants: a new ceiling for the bitrate or gaming hint takes effect
    /// in the running picture; another display, other decoders, or changing fast-display for
    /// gaming starts the picture afresh.
    fn configure(&mut self, display: Option<Display>, bitrate: Option<u32>, decoders: Option<Vec<Mode>>, gaming: Option<bool>) {
        if let Some(on) = gaming {
            if self.gaming != on {
                tracing::info!(gaming = on, "interactive gaming mode");
            }
            self.gaming = on;
        }
        let own = self.bitrate;
        let vdd_own = self.allowed.own_monitor.load(Ordering::Relaxed);
        let Some(l) = self.live.as_mut() else { return };
        let ceiling = bitrate.map(|b| {
            l.ceiling = b;
            if b == 0 { own } else { b.clamp(*BITRATE.start(), *BITRATE.end()) }
        });
        l.pipeline.configure(ceiling, gaming);
        if let Some(second) = &l.second {
            second.pipeline.configure(None, gaming);
        }
        let screen = display.unwrap_or(l.screen);
        let decoders = decoders.unwrap_or_else(|| l.decoders.clone());
        // Undo only a boost we actually applied. Respect a host's explicit fast-display
        // override and leave a second display attached.
        let want_fast = fast_display_for(self.gaming, self.fit != Fit::Keep && vdd_own);
        let change_refresh = l.second.is_none() && screen.placement != Placement::Mirror
            && change_fast_refresh(want_fast, l.fast_attempted, l.fast_display, screen.refresh, l.source_fps);
        if !want_fast && !l.fast_display {
            l.fast_attempted = false;
        }
        let same_modes = Self::common(&decoders) == l.common;
        if screen == l.screen && same_modes && !change_refresh {
            l.decoders = decoders;
            return;
        }
        tracing::info!(?screen, ?decoders, change_refresh, "the client asked for another picture");
        // The lab window loses its grant when its picture changes. The
        // desktop router validates the actual new geometry on each record.
        self.input.with(|s| { if let Some(lab) = &mut s.hid { lab.revoke(); } });
        if !change_refresh && same_modes && l.second.is_none() && self.fit != Fit::Keep && size_only(l.screen, screen) && let Some(refresh) = l.resize_refresh {
            let target = display::Mode { width: screen.width, height: screen.height, refresh };
            let resized = l.pipeline.follow_resize(|| {
                let area = self.screen.resize_listed(l.monitor, target, screen.placement == Placement::Main)?;
                if area.is_some() {
                    crate::dpi::apply(self.screen.device(), screen.scale);
                }
                Ok(area)
            });
            match resized {
                Ok(Some(at)) => {
                    let scale_changed = (l.screen.scale - screen.scale).abs() > f32::EPSILON;
                    l.screen = screen;
                    l.decoders = decoders;
                    if let Some(now) = self.allowed.now.lock().unwrap().as_mut() {
                        (now.width, now.height) = (at.width, at.height);
                    }
                    if scale_changed {
                        Self::send_pointer_curve_to(&l.link, screen, refresh);
                    }
                    tracing::info!(?target, monitor = l.monitor, "resized the running picture on the same monitor");
                    return;
                }
                Ok(None) => {}
                Err(e) => tracing::warn!("couldn't resize the running picture ({e:#}); starting it afresh"),
            }
        }
        // The old picture goes first; then the monitor changes, the client is told, and the
        // new picture starts. A resolution change keeps the desktop's pressed inputs live
        // through either restart attempt, even if the second picture also goes away.
        let mut pressed = (resolution_changed(l.screen, screen) || change_refresh).then(|| self.input.devices(|d| {
            let mut pressed = d.primary.injector.take_pressed();
            if let Some(second) = &mut d.second {
                pressed.move_pressed_from(&mut second.injector);
            }
            pressed
        }));
        let Some(old) = self.stop() else { return };
        let (link, cursor_apart, ceiling, name) = (old.link.clone(), old.cursor_apart, old.ceiling, old.name.clone());
        let (was_screen, was_decoders) = (old.screen, old.decoders.clone());
        drop(old);
        if let Err(e) = self.restart(name.clone(), screen, decoders, cursor_apart, ceiling, link.clone(), &mut pressed) {
            // Back to what worked, rather than leave the client with nothing.
            tracing::warn!("couldn't start that picture ({e}); going back to the one before");
            self.screen.release();
            if let Err(e) = self.restart(name, was_screen, was_decoders, cursor_apart, ceiling, link, &mut pressed) {
                tracing::error!("couldn't restore the picture: {e}");
            }
        }
    }

    fn send_pointer_curve_to(link: &Link, screen: Display, refresh: u32) {
        if link.wants_pointer_curve() {
            let dpi = (screen.scale.max(1.0) * 96.0).round() as u32;
            link.send_message(crate::pointer_curve::read(dpi, refresh));
        }
    }

    fn send_pointer_curve(&self, screen: Display, refresh: u32) {
        if let Some(live) = self.live.as_ref() {
            Self::send_pointer_curve_to(&live.link, screen, refresh);
        }
    }

    /// Start a picture for a client that already has one. The core numbers frames from 0 again
    /// when the client is told of the new picture, and what the picture is (its real size) is
    /// only known once it has started; so it starts held back, the client is told, and then
    /// it is let go.
    fn restart(&mut self, name: String, screen: Display, decoders: Vec<Mode>, cursor_apart: bool, ceiling: u32, link: Link, pressed: &mut Option<Injector>) -> Result<(), String> {
        let accept = self.start(name, screen, decoders, cursor_apart, ceiling, link.clone(), true)?;
        let refresh = accept.refresh;
        if !link.restart(accept) {
            drop(pressed.take());
            self.end(true);
            return Ok(());
        }
        self.send_pointer_curve(screen, refresh);
        if let Some(l) = &mut self.live {
            self.input.devices(|d| {
                if let Some(mut pressed) = pressed.take() {
                    d.primary.injector.move_pressed_from(&mut pressed);
                }
                if !hid::supervised() {
                    d.primary.injector.wake_pointer();
                }
            });
            l.pipeline.release();
        }
        Ok(())
    }
}

impl HostHandler for Host {
    fn default_bitrate(&mut self) -> u32 {
        self.bitrate
    }

    /// The core follows the network below the client's ceiling: the running encoder takes the
    /// new rate at its next turn, with no keyframe (the pipeline tells the client with `status`).
    fn bitrate(&mut self, bits_per_second: u32) {
        if let Some(l) = self.live.as_ref() {
            l.pipeline.set_bitrate(bits_per_second.clamp(*BITRATE.start(), *BITRATE.end()));
        }
    }

    fn connected(&mut self, client: &ClientInfo, link: Link) -> Result<Accept, String> {
        self.end(false);
        if self.allowed.paused.load(Ordering::Relaxed) {
            tracing::info!(name = %client.name, "a device came while sharing is off: turned away");
            return Err("sharing is switched off on this computer".into());
        }
        hid::status::reset();
        let hid = hid::Backend::open().inspect_err(|_| hid::status::set("error", None, Some("lab-unavailable")))?;
        if !hid::lab() {
            self.unlock_for(client)?;
        }
        let screen = client.display;
        tracing::info!(name = %client.name, ?screen, decoders = ?client.decoders, cursor_apart = client.cursor, "client");
        // The PC and its screens kept awake from now, not from when the picture has started:
        // a picture needs the desktop drawn. And screens that have already gone dark for want
        // of input are woken, which a request to keep them on doesn't do (seen 2026-11-28: after
        // the PC's 5 minutes, every device that came failed for want of a first frame).
        // wake_displays synthesizes a pointer event. An unattended lab
        // connection must not wake or move anything through SendInput.
        let asleep = if !hid::lab() { crate::awake::displays_asleep() } else { None };
        self.awake = crate::awake::Awake::new();
        if let Some((idle, timeout)) = asleep {
            tracing::info!(idle_s = idle, timeout_s = timeout, "the PC's displays are asleep (no input for longer than their timeout): waking them");
            crate::awake::wake_displays();
            // Monitors take a moment to come back (DisplayPort ones may have dropped off).
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        let desktop = hid::Desktop::start()?;
        let accepted = self.start(client.name.clone(), screen, client.decoders.clone(), client.cursor, 0, link, false).map_err(|e| match asleep {
            Some((idle, _)) if e.contains("frame channel didn't appear") => format!("this computer's displays were asleep (no input for {} min) and didn't wake to draw the picture: {e}", idle / 60),
            _ => e,
        });
        let accepted = accepted.inspect_err(|e| {
            tracing::error!("couldn't start the picture: {e}");
            self.awake = None;
        })?;
        self.send_pointer_curve(screen, accepted.refresh);
        if !hid::supervised() {
            self.input.devices(|d| d.primary.injector.wake_pointer());
            hid::status::set("active", Some("sendinput"), None);
        } else if let Some(d) = &desktop {
            if d.is_suspended() {
                hid::status::set("fallback", Some("sendinput"), Some("secure-desktop"));
            } else {
                hid::status::set("waiting", None, Some("first-input"));
            }
        }
        self.input.with(|s| {
            s.hid = hid;
            s.desktop = desktop;
            s.timing.connected();
        });
        Ok(accepted)
    }

    fn message(&mut self, message: &Message) {
        match message {
            Message::Configure { display, bitrate, decoders, gaming, .. } => self.configure(*display, *bitrate, decoders.clone(), *gaming),
            Message::Clipboard { on } => {
                self.clipboard_wanted = *on;
                self.share_clipboard(*on);
            }
            Message::OutputVolume { id, level, muted } => {
                if let Some(live) = self.live.as_mut() {
                    live.mixer.request(&live.link, *id, *level, *muted, crate::speakers::output_volume);
                }
            }
            Message::Sound { on, channels } => {
                self.send_sound(*on, *channels);
                if let Some(now) = self.allowed.now.lock().unwrap().as_mut() {
                    now.sound = self.sound.is_some();
                }
            }
            Message::Mic { on, .. } => self.take_microphone(*on),
            Message::Camera { on, codec, .. } => {
                if let (Some(l), true) = (self.live.as_ref(), *on) {
                    let (name, link) = (l.name.clone(), l.link.clone());
                    self.camera.take(true, codec, &name, link);
                } else {
                    self.camera.clear();
                }
            }
            // The device's word on a file this computer sent it.
            Message::FileResult { ok, message, .. } => {
                tracing::info!(ok, said = message, "the device answered for a file sent to it");
                let mut sent = self.allowed.sent.lock().unwrap();
                *sent = (sent.0 + 1, *ok, message.clone());
            }
            Message::Display { index: 1, on, display, side, .. } => self.second_display(*on, *display, *side),
            Message::DisplayKeyframe { index: 1 } => {
                if let Some(second) = self.live.as_ref().and_then(|l| l.second.as_ref()) {
                    second.pipeline.request_keyframe();
                }
            }
            _ => {}
        }
    }

    fn camera(&mut self, frame: &remoteman_core::Frame) {
        self.camera.frame(frame);
    }

    fn mic(&mut self, packet: &Packet) {
        if let Some(microphone) = &self.microphone {
            // A hole in the numbers is packets lost on the way (a pause leaves none).
            let (packets, missing, last) = &mut self.mic_count;
            *packets += 1;
            if let (Some(last), false) = (*last, packet.start) {
                let gap = packet.seq.wrapping_sub(last).wrapping_sub(1);
                if gap < 1000 {
                    *missing += gap;
                }
            }
            *last = Some(packet.seq);
            microphone.push(&packet.data);
        }
    }

    fn blob(&mut self, event: &BlobEvent) {
        // A blob of a kind that isn't taken never gets an entry, so its content and its end
        // fall through.
        let (is_file, is_copy) = match event {
            BlobEvent::Open { kind, .. } => (*kind == BLOB_FILE, *kind == BLOB_CLIPBOARD),
            other => self.live.as_ref().map_or((false, false), |l| (l.files.has(other.id()), l.copied.contains_key(&other.id()))),
        };
        if is_file {
            let allowed = self.allowed.files.load(Ordering::Relaxed);
            if let Some(l) = self.live.as_mut() {
                l.files.event(event, allowed, &l.link);
            }
        } else if is_copy {
            self.copied(event);
        }
    }

    fn keyframe(&mut self) {
        if let Some(l) = &self.live {
            l.pipeline.request_keyframe();
        }
    }

    fn lost(&mut self, first: u32, last: u32) {
        if let Some(l) = &self.live {
            l.pipeline.report_lost(first, last);
        }
    }

    fn gaming(&mut self, on: bool) {
        if self.gaming != on {
            self.configure(None, None, None, Some(on));
        }
    }

    fn rtt_us(&mut self, rtt_us: u64) {
        self.rtt_us = rtt_us;
        if let Some(l) = &self.live {
            l.pipeline.set_rtt_us(rtt_us);
            if let Some(second) = &l.second {
                second.pipeline.set_rtt_us(rtt_us);
            }
        }
    }

    fn vsync_phase(&mut self, phase: VsyncDatagram) {
        self.vsync_phase = Some(phase);
        if let Some(l) = &self.live {
            l.pipeline.set_vsync_phase(phase);
        }
    }

    fn supervised_input(&self) -> bool { hid::supervised() }

    fn input_clock(&self) -> Option<fn() -> i64> {
        if hid::lab() { return Some(crate::input_timing::qpc); }
        match &self.input {
            InputPath::Local(s) => s.timing.clock(),
            InputPath::Shared(_) => None, // Only queried once, before the first connection.
        }
    }

    fn input_backend(&mut self) -> Option<Box<dyn InputBackend>> {
        if !crate::input::default_on(std::env::var("RM_INPUT_WORKER").ok().as_deref()) {
            return None;
        }
        Some(Box::new(self.input.worker()))
    }

    fn begin_input(&mut self, stamp: InputStamp) { self.input.with(|s| s.timing.begin(stamp, false)); }
    fn end_input(&mut self) { self.input.with(Inputs::end_timing); }
    fn release_input(&mut self, up: Event) { self.input.with(|s| s.release_input(&up)); }
    fn input(&mut self, event: Event) { self.input.with(|s| s.input(event)); }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> { self.input.with(|s| s.click(button, probe)) }
    fn button_at(&mut self, x: f32, y: f32, button: Button, down: bool, receipt: Option<bool>) -> Option<ClickSample> {
        self.input.with(|s| s.button_at(x, y, button, down, receipt))
    }
    fn pointer_moved(&mut self) { self.input.with(|s| s.pointer_moved()); }

    fn left(&mut self) {
        self.end(true);
        // Only left() guarantees that the worker has been joined. A failed
        // picture restart can also call end() while the worker is paused.
        if matches!(self.input, InputPath::Shared(_)) {
            self.input = InputPath::Local(Box::default());
        }
    }
}

impl InputBackend for InputWorker {
    fn bind_permission(&mut self, live: Arc<dyn Fn() -> bool + Send + Sync>) {
        self.input.with(|s| {
            if let Some(desktop) = &mut s.desktop { desktop.bind(live); }
        });
    }

    fn maintenance_interval(&self) -> Option<std::time::Duration> {
        hid::supervised().then_some(std::time::Duration::from_millis(100))
    }

    fn maintain_fenced(&mut self, authorized: bool, held: bool) {
        // The picture can be absent while the handler changes displays.
        // Only maintain the existing lease. Native cleanup resumes afterwards.
        self.input.with(|s| {
            let native_held = s.native_held();
            if let Some(desktop) = &mut s.desktop {
                if authorized { desktop.maintain(held, native_held); } else { desktop.close("session"); }
            }
        });
    }

    fn maintain_input(&mut self, live: bool) {
        self.input.with(|s| {
            let native_held = s.native_held();
            if let Some(desktop) = &mut s.desktop {
                if !desktop.maintain(live, native_held) { s.release_native(); }
                return;
            }
            let area = s.single_area();
            if let Some(hid) = &mut s.hid { hid.maintain(area, live); }
        });
    }

    fn release_input(&mut self, up: Event) { self.input.with(|s| s.release_input(&up)); }
    fn finish_input(&mut self) { self.input.with(Inputs::revoke_hid); }
    fn revoke_input(&mut self) { self.input.with(Inputs::revoke_hid); }
    fn begin_input(&mut self, stamp: InputStamp) {
        crate::priority::boost_input_thread_once();
        self.input.with(|s| match &mut s.hid {
            Some(hid) => hid.begin(stamp.recv),
            None => s.timing.begin(stamp, true),
        });
    }
    fn end_input(&mut self) { self.input.with(Inputs::end_timing); }
    fn input(&mut self, event: Event) { self.input.with(|s| s.input(event)); }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> { self.input.with(|s| s.click(button, probe)) }
    fn button_at(&mut self, x: f32, y: f32, button: Button, down: bool, receipt: Option<bool>) -> Option<ClickSample> {
        self.input.with(|s| s.button_at(x, y, button, down, receipt))
    }
    fn pointer_moved(&mut self) { self.input.with(|s| s.pointer_moved()); }
}

impl Inputs {
    fn single_area(&self) -> Option<display::Area> {
        self.devices.as_ref().filter(|d| d.target == 0 && d.second.is_none()).map(|d| d.primary.injector.area())
    }

    fn revoke_hid(&mut self) {
        if let Some(hid) = &mut self.hid { hid.revoke(); }
        if let Some(desktop) = &mut self.desktop {
            desktop.close("session");
            self.release_native();
        }
    }

    // A native drag or overflow key can outlive a *different* failing HID
    // report. Only release what the two native injectors actually own.
    fn release_native(&mut self) {
        if let Some(devices) = &mut self.devices {
            devices.primary.injector.release_all();
            if let Some(second) = &mut devices.second { second.injector.release_all(); }
        }
    }

    fn native_held(&self) -> bool {
        self.devices.as_ref().is_some_and(|d| {
            d.primary.injector.has_held()
                || d.second.as_ref().is_some_and(|s| s.injector.has_held())
        })
    }

    // A selected lab backend owns *all* input, even while waiting for
    // consent or after a failure. Never retry a report through SendInput.
    fn route_hid(&mut self, event: &Event) -> bool {
        let was_suspended = self.desktop.as_ref().is_some_and(hid::Desktop::is_suspended);
        let native_held = self.native_held();
        let action = if self.hid.is_none() && self.desktop.is_none() {
            hid::Action::Native
        } else {
            let area = self.single_area();
            if let Some(desktop) = &mut self.desktop {
                let display = self.devices.as_ref().is_some_and(|d| d.target == 0 || (d.target == 1 && d.second.is_some()));
                if !display && hid::needs_display(event) {
                    hid::Action::Refused
                } else {
                    desktop.route(area, event, native_held)
                }
            } else if self.hid.as_mut().is_some_and(|lab| lab.send(area, event)) {
                hid::Action::Handled
            } else {
                hid::Action::Refused
            }
        };
        if matches!(action, hid::Action::Native) {
            hid::status::native();
            return false;
        }
        let became_suspended = !was_suspended && self.desktop.as_ref().is_some_and(hid::Desktop::is_suspended);
        if became_suspended || self.desktop.as_ref().is_some_and(hid::Desktop::closed) {
            self.release_native();
        }
        if matches!(action, hid::Action::Refused)
            && matches!(event, Event::PointerTo { .. } | Event::PointerBy { .. } | Event::ButtonAt { .. })
            && let Some(d) = &self.devices
        {
            d.link.motion_refused();
        }
        if matches!(action, hid::Action::Handled) && matches!(event, Event::PointerTo { .. } | Event::ButtonAt { .. })
            && let Some(d) = &mut self.devices
        {
            d.primary.injector.clear_relative_remainder();
        }
        true
    }

    fn release_input(&mut self, up: &Event) {
        if self.hid.is_some() || self.desktop.is_some() {
            self.revoke_hid();
            return;
        }
        let Some(devices) = self.devices.as_mut() else { return };
        devices.primary.injector.release_held(up);
        if let Some(second) = &mut devices.second { second.injector.release_held(up); }
    }

    fn end_timing(&mut self) {
        self.timing.end_with_clock(|| self.devices.as_ref().map(|d| d.link.now_us()));
    }

    fn input(&mut self, event: Event) {
        crate::priority::boost_input_thread_once();
        if let Event::ButtonAt { x, y, button, down } = event {
            self.button_at(x, y, button, down, None);
            return;
        }
        if self.route_hid(&event) { return; }
        if let Event::Text(text) = &event
            && let Some(desktop) = &mut self.desktop
            && let Some(devices) = self.devices.as_mut()
        {
            // Text injection can last seconds. Interrupt it on loss of
            // authorization and maintain a held chord between characters.
            devices.primary.injector.text(text, || desktop.maintain(true, false));
            if desktop.closed() { self.release_native(); }
            return;
        }
        let Some(l) = self.devices.as_mut() else { return };
        // Which of its displays the pointer is on from here on.
        if let Event::Display(index) = event {
            l.target = index;
            return;
        }
        let second = l.second.as_mut().map(|second| &mut second.injector);
        let injector = input_to(&mut l.primary.injector, second, l.target, &event);
        let before = injector.refused_count();
        injector.inject_with_timing(&event, self.timing.current());
        if let Event::Button { button, .. } = event && let Some(desktop) = &mut self.desktop {
            desktop.native_button(button, injector.holds_button(button));
        }
        if matches!(event, Event::PointerBy { .. } | Event::PointerTo { .. }) && injector.refused_count() != before {
            l.link.motion_refused();
        }
    }

    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> {
        self.button(Event::Button { button, down: true }, Some(probe))
    }

    fn button_at(&mut self, x: f32, y: f32, button: Button, down: bool, receipt: Option<bool>) -> Option<ClickSample> {
        self.button(Event::ButtonAt { x, y, button, down }, receipt)
    }

    fn button(&mut self, event: Event, receipt: Option<bool>) -> Option<ClickSample> {
        crate::priority::boost_input_thread_once();
        // VHF acceptance cannot attest to the window's click position.
        if self.route_hid(&event) { return None; }
        let l = self.devices.as_mut()?;
        let display = l.target == 0 || (l.target == 1 && l.second.is_some());
        let second = l.second.as_mut().map(|second| &mut second.injector);
        let injector = input_to(&mut l.primary.injector, second, l.target, &event);
        let sampler = l.click_probe.as_mut().filter(|_| l.target == 0 && receipt.is_some());
        let mut before = None;
        let mut timing = self.timing.current();
        let probe = |timing: Option<&mut crate::input_timing::Injection>| {
            if receipt == Some(true) && let Some(s) = sampler.as_ref() {
                before = measure(timing.map(|t| &mut t.before), || s.before());
            }
        };
        let (button, accepted) = match event {
            Event::Button { button, down: true } => (button, injector.press(button, timing.as_deref_mut(), probe)),
            Event::ButtonAt { x, y, button, down } => {
                let result = injector.button_at(display.then_some((x, y)), button, down, timing.as_deref_mut(), probe);
                if !result.positioned {
                    l.link.motion_refused();
                }
                (button, result.fresh)
            }
            _ => unreachable!(),
        };
        if let Some(desktop) = &mut self.desktop {
            desktop.native_button(button, injector.holds_button(button));
        }
        if !accepted {
            return None;
        }
        let sampler = sampler?;
        let after = measure(timing.map(|t| &mut t.after), || sampler.after())?;
        Some(ClickSample { before, after })
    }

    fn pointer_moved(&self) {
        let Some(l) = self.devices.as_ref() else { return };
        if let Some(c) = &l.primary.cursor {
            c.wake();
        }
        if let Some(s) = &l.second
            && let Some(c) = &s.cursor
        {
            c.wake();
        }
    }
}

impl Host {
    /// The session ends. `last`: no other device is about to take its place (then the setting
    /// "lock when a device disconnects" applies).
    fn end(&mut self, last: bool) {
        self.gaming = false;
        self.rtt_us = 0;
        self.vsync_phase = None;
        self.input.with(|s| { s.hid.take(); s.desktop.take(); });
        hid::status::set("idle", None, None);
        *self.allowed.now.lock().unwrap() = None;
        self.clipboard_wanted = false;
        self.take_microphone(false);
        self.camera.clear();
        self.sound = None;
        // The speakers back as they were, after the sound has stopped recording from Steam's.
        self.switched = None;
        let was_up = self.live.is_some();
        if let Some(l) = self.stop() {
            drop(l);
            self.screen.release();
            tracing::info!("the client is gone");
        }
        // The PC may sleep again only once the screens are back and the driver's monitor is
        // unplugged. Let go before, and a PC idle past its display timeout switches its screens
        // off at once, in the middle of that: the driver's DESTROYMONITOR then blocked for 5½
        // minutes, and the cursor with it (2026-12-14, a device that came while the screens
        // were asleep).
        self.awake = None;
        // Unlocked for that device: locked again now that it has gone.
        if std::mem::take(&mut self.unlocked_for_client) {
            let locked = crate::desk::lock_now();
            tracing::info!(locked, "the device that unlocked this computer has gone: locked again");
        } else if last && was_up && self.allowed.lock_on_leave.load(Ordering::Relaxed) && !crate::desk::locked() {
            let locked = crate::desk::lock_now();
            tracing::info!(locked, "the device has gone: this computer is locked (the owner's setting)");
        }
        self.input.with(|s| s.timing.disconnect());
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    #[test]
    fn only_a_valid_size_change_on_a_virtual_display_qualifies() {
        let old = Display { width: 1280, height: 720, refresh: 60, scale: 2.0, placement: Placement::Only, hdr: false, headroom: 0.0 };
        let new = Display { width: 1920, height: 1080, ..old };
        assert!(size_only(old, new));
        assert!(size_only(new, old));
        assert!(size_only(old, Display { width: 64, height: 8192, ..old }));
        for other in [old, Display { width: 1921, ..new }, Display { width: 62, ..new }, Display { height: 8194, ..new },
            Display { refresh: 120, ..new }, Display { scale: 1.0, ..new }, Display { placement: Placement::Main, ..new },
            Display { hdr: true, ..new }, Display { headroom: 1.5, ..new }] {
            assert!(!size_only(old, other), "{other:?}");
        }
        assert!(!size_only(Display { placement: Placement::Mirror, ..old }, Display { placement: Placement::Mirror, ..new }));
        // A size the host rejects still takes the existing picture's rollback path.
        assert!(resolution_changed(old, Display { width: 1921, ..new }));
        assert!(resolution_changed(old, Display { refresh: 120, scale: 1.0, ..new }));
        assert!(!resolution_changed(old, Display { refresh: 120, ..old }));
        assert!(!resolution_changed(old, Display { placement: Placement::Main, ..new }));
    }

    #[test]
    fn a_mouse_button_can_be_released_on_either_display() {
        let area = Area { left: 0, top: 0, width: 1280, height: 720 };
        let (mut primary, main_packets) = Injector::recording(area);
        let (mut second, second_packets) = Injector::recording(Area { left: -1920, width: 1920, ..area });
        for (button, from, to) in [(Button::Back, 1, 0), (Button::Forward, 0, 1)] {
            let down = Event::Button { button, down: true };
            let up = Event::Button { button, down: false };
            input_to(&mut primary, Some(&mut second), from, &down).inject(&down);
            input_to(&mut primary, Some(&mut second), to, &up).inject(&up);
        }
        primary.release_all();
        second.release_all();
        assert_eq!(main_packets.lock().unwrap().len(), 2);
        assert_eq!(second_packets.lock().unwrap().len(), 2);
    }

    #[test]
    fn positioned_release_uses_destination_and_clears_both_displays_fractions() {
        let area = Area { left: 0, top: 0, width: 1280, height: 720 };
        let (mut primary, main_packets) = Injector::recording(area);
        let (mut second, second_packets) = Injector::recording(Area { left: -1280, ..area });
        let half = Event::PointerBy { dx: 0.5, dy: 0.0 };
        let down = Event::ButtonAt { x: 0.2, y: 0.3, button: Button::Back, down: true };
        let up = Event::ButtonAt { x: 0.9, y: 0.7, button: Button::Back, down: false };
        input_to(&mut primary, Some(&mut second), 0, &down).inject(&down);
        for target in [0, 1] {
            input_to(&mut primary, Some(&mut second), target, &half).inject(&half);
        }
        let destination = input_to(&mut primary, Some(&mut second), 1, &up);
        assert!(destination.holds_button(Button::Back));
        destination.inject(&up);
        assert!(!primary.holds_button(Button::Back) && !second.holds_button(Button::Back));
        for target in [0, 1] {
            input_to(&mut primary, Some(&mut second), target, &half).inject(&half);
        }
        primary.release_all();
        second.release_all();
        assert_eq!(main_packets.lock().unwrap().len(), 2);
        assert_eq!(second_packets.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_refused_move_blocks_a_repeated_press_owned_by_the_other_display() {
        let area = Area { left: 0, top: 0, width: 1280, height: 720 };
        let (mut primary, main_packets) = Injector::recording(area);
        let (mut second, second_packets) = Injector::recording(Area { left: -1280, ..area });
        let down = Event::Button { button: Button::Left, down: true };
        let up = Event::Button { button: Button::Left, down: false };
        let target = Event::PointerTo { x: 0.5, y: 0.5 };
        let half = Event::PointerBy { dx: 0.5, dy: 0.0 };
        input_to(&mut primary, Some(&mut second), 0, &half).inject(&half);
        input_to(&mut primary, Some(&mut second), 0, &down).inject(&down);
        second.recorded_result = (true, false);
        input_to(&mut primary, Some(&mut second), 1, &target).inject(&target);
        input_to(&mut primary, Some(&mut second), 1, &down).inject(&down);
        input_to(&mut primary, Some(&mut second), 1, &up).inject(&up);
        assert_eq!(main_packets.lock().unwrap().len(), 2);
        assert!(!primary.holds_button(Button::Left));
        second.recorded_result = (true, true);
        input_to(&mut primary, Some(&mut second), 1, &target).inject(&target);
        assert!(input_to(&mut primary, Some(&mut second), 0, &down).press(Button::Left, None, |_| {}));
        input_to(&mut primary, Some(&mut second), 0, &half).inject(&half);
        assert_eq!(main_packets.lock().unwrap().len(), 3);
        assert_eq!(second_packets.lock().unwrap().len(), 2);
    }

    #[test]
    fn primary_picture_restart_keeps_inputs_from_both_displays() {
        let area = Area { left: 0, top: 0, width: 1280, height: 720 };
        let (mut primary, main_packets) = Injector::recording(area);
        let (mut second, second_packets) = Injector::recording(Area { left: -1920, width: 1920, ..area });
        let key = Event::Key { usage: 0xe1, down: true };
        let button = Event::Button { button: Button::Back, down: true };
        input_to(&mut primary, Some(&mut second), 1, &key).inject(&key);
        input_to(&mut primary, Some(&mut second), 1, &button).inject(&button);
        let mut pressed = primary.take_pressed();
        pressed.move_pressed_from(&mut second);
        drop(primary);
        drop(second);

        let (mut new, new_packets) = Injector::recording(Area { width: 1920, height: 1080, ..area });
        new.move_pressed_from(&mut pressed);
        drop(pressed);
        assert!(new.holds_button(Button::Back));
        assert!(new_packets.lock().unwrap().is_empty());
        new.release_all();
        drop(new);
        assert_eq!(new_packets.lock().unwrap().len(), 2);
        assert_eq!(main_packets.lock().unwrap().len(), 1);
        assert_eq!(second_packets.lock().unwrap().len(), 1);
    }
}

#[cfg(test)]
mod fast_display_tests {
    use super::{change_fast_refresh, fast_display_policy, fast_refresh};

    #[test]
    fn only_a_real_refresh_boost_needs_undoing() {
        assert!(change_fast_refresh(true, false, false, 60, 60));
        assert!(!change_fast_refresh(true, true, true, 60, 240));
        assert!(change_fast_refresh(false, true, true, 60, 240));
        // A failed attempt or an already fast monitor needs no display restart.
        assert!(!change_fast_refresh(false, true, false, 60, 60));
        assert!(!change_fast_refresh(true, false, false, 240, 240));
        assert!(!change_fast_refresh(false, true, false, 240, 240));
    }

    #[test]
    fn the_fastest_multiple_up_to_240() {
        for (asked, monitor) in [(30, 240), (60, 240), (75, 225), (90, 180), (100, 200), (120, 240), (144, 144), (165, 165), (240, 240), (500, 240), (0, 240)] {
            assert_eq!(fast_refresh(asked), monitor, "asked {asked}");
        }
    }

    #[test]
    fn gaming_auto_enables_fast_display_unless_explicitly_overridden() {
        // Default (no CLI override): off in desktop, on in gaming when VDD supports own monitor.
        assert!(!fast_display_policy(false, false, false, true));
        assert!(fast_display_policy(false, false, true, true));
        assert!(!fast_display_policy(false, false, true, false));
        // Explicit `--fast-display no`: stays off even in gaming mode.
        assert!(!fast_display_policy(false, true, true, true));
        // Explicit `--fast-display yes`: stays on even outside gaming mode.
        assert!(fast_display_policy(true, true, false, true));
    }

    #[test]
    fn common_modes_preserve_client_depth_preference_and_hdr_requires_ten_bit() {
        use super::{Chroma, Codec, Host, Mode};
        let hevc8 = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 };
        let av1_8 = Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 };
        let hevc10 = Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 };
        let av1_10 = Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 };

        assert_eq!(Host::common(&[hevc8, av1_8, av1_10, hevc10]), vec![hevc8, av1_8, av1_10, hevc10]);
        assert_eq!(Host::common(&[av1_10, hevc10, hevc8]), vec![av1_10, hevc10, hevc8]);
        assert!(Host::hdr_wanted(true, true, &[hevc8, hevc10]));
        assert!(!Host::hdr_wanted(true, true, &[hevc8, av1_8]));
        assert!(!Host::hdr_wanted(false, true, &[hevc10]));
        assert!(!Host::hdr_wanted(true, false, &[hevc10]));
    }
}
