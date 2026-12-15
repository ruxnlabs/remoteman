//! What the host does for a client: the monitor brought to its size, the picture out, its input
//! in, the cursor apart if it asks. The connection itself is the shared core's. Built like the
//! Linux agent's session, with less: no second display, no unlocking, and the
//! display is the driver's one monitor brought to the device's size, not a monitor of its own.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use remoteman_core::host::{Accept, ClickSample, ClientInfo, HostHandler, InputBackend, InputStamp, Link};
use remoteman_core::media::{BLOB_CLIPBOARD, BLOB_FILE, CLIPBOARD_LIMIT, ClipboardHeader};
use remoteman_core::{BlobEvent, Button, Chroma, Codec, Display, Event, Message, Mode, Packet, Placement, Side};

use crate::clipboard::Clipboard;
use crate::control::{Allowed, Now};
use crate::files::Files;
use crate::sound::{self, Microphone, Speaker};

use crate::cursor::{ClickProbe, Cursor};
use crate::display::{self, Area, Fit, Place, Screen};
use crate::encode;
use crate::input::Injector;
use crate::input_timing::{Timing, measure};
use crate::pipeline::{self, Pipeline};

/// The lowest and highest bitrate a client may ask for, in bits a second. A client's ceiling
/// is the rate the picture starts at, and the network's rate follows below it. 300 Mbit/s, as
/// the Mac viewer offers. With the rate buffer of 60 Hz's frame, a high ceiling is what lets a
/// picture that changes all over (a window opening) come out sharp at 240 Hz.
const BITRATE: std::ops::RangeInclusive<u32> = 1_000_000..=300_000_000;

/// A client being served.
struct Live {
    mixer: remoteman_core::host::OutputMixer,
    pipeline: Pipeline,
    monitor: u32,
    /// An in-place resize keeps the negotiated source and stream rates. If the monitor
    /// didn't give us the requested rate, negotiate it again at the new size.
    resize_refresh: Option<u32>,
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
    /// What the client copied, on its way in: its type and the content so far.
    copied: BTreeMap<u32, (String, Vec<u8>)>,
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
        Event::PointerTo { .. } | Event::PointerBy { .. } | Event::Scroll { .. } | Event::Touch { .. } => target == 1,
        _ => false,
    };
    if on_second { second } else { primary }
}

/// Give the device's own monitor a faster mode than the device asked for (`fast_refresh`), and
/// cap the stream at the device's rate. Windows composes the monitor at its mode's rate, and a
/// game that draws slower than that has its frames put on that grid: 100 a second on a 144 Hz
/// monitor come 7, 7 and 14 ms apart before anything is encoded. On a 240 Hz grid they come
/// within 4.2 ms of when they were drawn, which a viewer that varies its refresh (or paces by
/// the capture time) then shows as drawn. The driver hands over a frame only when something
/// changed, so a still desktop costs nothing more. Off until measured on a PC (`--fast-display`).
pub static FAST_DISPLAY: AtomicBool = AtomicBool::new(false);

/// The fastest multiple of the rate asked for that is at most 240 Hz: 60 becomes 240, 90 180,
/// 120 240, and 144 stays 144. A multiple, so that each frame the stream sends at the device's
/// rate is one the monitor showed on the stream's own beat.
pub fn fast_refresh(asked: u32) -> u32 {
    let asked = asked.clamp(1, 240);
    asked * (240 / asked)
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
}

/// How many wrong passwords in a row before none are taken for a while (Windows' own limit on
/// wrong tries counts them too), and for how long.
const WRONG_TRIES: u32 = 5;
const WRONG_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

impl Host {
    pub fn new(screen: Screen, bitrate: u32, fit: Fit, allowed: Allowed) -> Self {
        let input = InputPath::Local(Box::new(Inputs { timing: Timing::from_env(), ..Default::default() }));
        Self { input, screen, bitrate, fit, allowed, clipboard_wanted: false, copies: Arc::default(), sound: None, microphone: None, mic_count: (0, 0, None), camera: Default::default(), live: None, unlocked_for_client: false, wrong: (0, None), awake: None, switched: None }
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
        let fast = FAST_DISPLAY.load(Ordering::Relaxed) && !mirror;
        let given = if fast { display::Mode { refresh: fast_refresh(want.refresh), ..want } } else { want };
        if given != want {
            tracing::info!(asked = want.refresh, monitor = given.refresh, "the device's monitor runs faster than the stream (--fast-display)");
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
        // A display that asked for HDR: the monitor shows it (if the encoder can say so), and
        // its picture is BT.2020 PQ. A mirrored monitor is left as its owner has it.
        let hdr_wanted = screen.hdr && self.allowed.hdr.load(Ordering::Relaxed);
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
        let cursor = Cursor::start(cursor_apart.then(|| link.clone()), area.clone(), (!cursor_apart).then(|| drawn.clone())).inspect_err(|e| tracing::warn!("couldn't start following the cursor: {e}")).ok();
        if !cursor_apart {
            tracing::info!("this client doesn't draw the pointer: it is drawn into the picture");
        }
        let rumble_link = link.clone();
        let click_probe = cursor_apart.then(|| ClickProbe::new(area.clone()));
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
        self.live = Some(Live { mixer: Default::default(), pipeline, monitor, resize_refresh, link, screen, decoders, cursor_apart, common: modes, ceiling, name: name.clone(), files: Files::default(), clipboard: None, copied: BTreeMap::new(), mode: started.mode, second: None, _hdr: hdr });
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
        let Some(l) = self.live.as_mut() else { return };
        let mut pressed = None;
        if let Some(second) = l.second.take() {
            let (mut device, target) = self.input.devices(|d| {
                (d.second.take().expect("second display input"), std::mem::take(&mut d.target))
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
            resized: Box::new(|_, _| {}),
        };
        match Pipeline::start(settings, second) {
            Ok((pipeline, _)) => {
                let cursor = Cursor::start(None, area.clone(), Some(drawn)).inspect_err(|e| tracing::warn!("couldn't follow the cursor for the second display: {e}")).ok();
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
        match event {
            BlobEvent::Open { id, header, .. } => {
                let Ok(h) = serde_json::from_str::<ClipboardHeader>(header) else { return };
                if l.clipboard.is_some() && h.size <= CLIPBOARD_LIMIT {
                    l.copied.insert(*id, (h.mime, Vec::with_capacity(h.size as usize)));
                }
            }
            BlobEvent::Data { id, bytes } => {
                let over = l.copied.get_mut(id).is_some_and(|c| {
                    c.1.extend_from_slice(bytes);
                    c.1.len() as u64 > CLIPBOARD_LIMIT
                });
                if over {
                    l.copied.remove(id);
                }
            }
            BlobEvent::Close { id, complete } => {
                let (Some((mime, bytes)), Some(clipboard), true) = (l.copied.remove(id), l.clipboard.as_ref(), *complete) else { return };
                let mime = if mime.starts_with("text/plain") {
                    crate::clipboard::TEXT
                } else if mime == crate::clipboard::PNG {
                    crate::clipboard::PNG
                } else {
                    return tracing::info!(kind = mime, "the device copied something this host doesn't take (text and PNG only)");
                };
                clipboard.offer(crate::clipboard::Copied { mime, bytes });
            }
        }
    }

    /// Send the desktop's sound to the client, or stop.
    fn send_sound(&mut self, on: bool) {
        self.sound = None;
        self.switched = None;
        let (Some(l), true) = (self.live.as_ref(), on) else { return };
        // The PC's own speakers go quiet while the device listens (if the owner allows it and
        // Steam's speakers exist); the sound is then recorded from those.
        if self.allowed.speakers_follow.load(Ordering::Relaxed) {
            self.switched = crate::speakers::Switched::engage();
        }
        l.link.send_message(Message::SoundFormat { codec: "opus".into(), rate: sound::SAMPLE_RATE, channels: 2, frame_us: sound::FRAME_US as u32 });
        match Speaker::start(l.link.clone()) {
            Ok(speaker) => self.sound = Some(speaker),
            Err(e) => tracing::warn!("couldn't send the desktop's sound: {e:#}"),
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

    /// The client changed what it wants: a new ceiling for the bitrate takes effect in the
    /// running picture; another display or other decoders start the picture afresh.
    fn configure(&mut self, display: Option<Display>, bitrate: Option<u32>, decoders: Option<Vec<Mode>>) {
        let own = self.bitrate;
        let Some(l) = self.live.as_mut() else { return };
        if let Some(b) = bitrate {
            l.ceiling = b;
            l.pipeline.set_bitrate(if b == 0 { own } else { b.clamp(*BITRATE.start(), *BITRATE.end()) });
        }
        let screen = display.unwrap_or(l.screen);
        let decoders = decoders.unwrap_or_else(|| l.decoders.clone());
        // Another picture only if the display differs, or the modes to choose from do.
        let same_modes = Self::common(&decoders) == l.common;
        if screen == l.screen && same_modes {
            l.decoders = decoders;
            return;
        }
        tracing::info!(?screen, ?decoders, "the client asked for another picture");
        if same_modes && l.second.is_none() && self.fit != Fit::Keep && size_only(l.screen, screen) && let Some(refresh) = l.resize_refresh {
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
                    l.screen = screen;
                    l.decoders = decoders;
                    if let Some(now) = self.allowed.now.lock().unwrap().as_mut() {
                        (now.width, now.height) = (at.width, at.height);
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
        let mut pressed = resolution_changed(l.screen, screen).then(|| self.input.devices(|d| {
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

    /// Start a picture for a client that already has one. The core numbers frames from 0 again
    /// when the client is told of the new picture, and what the picture is (its real size) is
    /// only known once it has started; so it starts held back, the client is told, and then
    /// it is let go.
    fn restart(&mut self, name: String, screen: Display, decoders: Vec<Mode>, cursor_apart: bool, ceiling: u32, link: Link, pressed: &mut Option<Injector>) -> Result<(), String> {
        let accept = self.start(name, screen, decoders, cursor_apart, ceiling, link.clone(), true)?;
        if !link.restart(accept) {
            drop(pressed.take());
            self.end(true);
            return Ok(());
        }
        if let Some(l) = &mut self.live {
            self.input.devices(|d| {
                if let Some(mut pressed) = pressed.take() {
                    d.primary.injector.move_pressed_from(&mut pressed);
                }
                d.primary.injector.wake_pointer();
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
        self.unlock_for(client)?;
        let screen = client.display;
        tracing::info!(name = %client.name, ?screen, decoders = ?client.decoders, cursor_apart = client.cursor, "client");
        // The PC and its screens kept awake from now, not from when the picture has started:
        // a picture needs the desktop drawn. And screens that have already gone dark for want
        // of input are woken, which a request to keep them on doesn't do (seen 2026-11-28: after
        // the PC's 5 minutes, every device that came failed for want of a first frame).
        let asleep = crate::awake::displays_asleep();
        self.awake = crate::awake::Awake::new();
        if let Some((idle, timeout)) = asleep {
            tracing::info!(idle_s = idle, timeout_s = timeout, "the PC's displays are asleep (no input for longer than their timeout): waking them");
            crate::awake::wake_displays();
            // Monitors take a moment to come back (DisplayPort ones may have dropped off).
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        let accepted = self.start(client.name.clone(), screen, client.decoders.clone(), client.cursor, 0, link, false).map_err(|e| match asleep {
            Some((idle, _)) if e.contains("frame channel didn't appear") => format!("this computer's displays were asleep (no input for {} min) and didn't wake to draw the picture: {e}", idle / 60),
            _ => e,
        });
        let accepted = accepted.inspect_err(|e| {
            tracing::error!("couldn't start the picture: {e}");
            self.awake = None;
        })?;
        self.input.devices(|d| d.primary.injector.wake_pointer());
        self.input.with(|s| s.timing.connected());
        Ok(accepted)
    }

    fn message(&mut self, message: &Message) {
        match message {
            Message::Configure { display, bitrate, decoders, .. } => self.configure(*display, *bitrate, decoders.clone()),
            Message::Clipboard { on } => {
                self.clipboard_wanted = *on;
                self.share_clipboard(*on);
            }
            Message::OutputVolume { id, level, muted } => {
                if let Some(live) = self.live.as_mut() {
                    live.mixer.request(&live.link, *id, *level, *muted, crate::speakers::output_volume);
                }
            }
            Message::Sound { on } => {
                self.send_sound(*on);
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

    fn input_clock(&self) -> Option<fn() -> i64> {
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
    fn end_input(&mut self) { self.input.with(|s| s.timing.end()); }
    fn input(&mut self, event: Event) { self.input.with(|s| s.input(event)); }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> { self.input.with(|s| s.click(button, probe)) }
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
    fn begin_input(&mut self, stamp: InputStamp) { self.input.with(|s| s.timing.begin(stamp, true)); }
    fn end_input(&mut self) { self.input.with(|s| s.timing.end()); }
    fn input(&mut self, event: Event) { self.input.with(|s| s.input(event)); }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> { self.input.with(|s| s.click(button, probe)) }
    fn pointer_moved(&mut self) { self.input.with(|s| s.pointer_moved()); }
}

impl Inputs {
    fn input(&mut self, event: Event) {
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
        if matches!(event, Event::PointerBy { .. }) && injector.refused_count() != before {
            l.link.motion_refused();
        }
    }

    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> {
        let l = self.devices.as_mut()?;
        let second = l.second.as_mut().map(|second| &mut second.injector);
        let injector = input_to(&mut l.primary.injector, second, l.target, &Event::Button { button, down: true });
        // Route the press as usual, even when the display has no cursor channel.
        let sampler = l.click_probe.as_mut().filter(|_| l.target == 0);
        let mut before = None;
        let mut timing = self.timing.current();
        let accepted = injector.press(button, timing.as_deref_mut(), |timing| {
            if probe && let Some(s) = sampler.as_ref() {
                before = measure(timing.map(|t| &mut t.before), || s.before());
            }
        });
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
    use super::fast_refresh;

    #[test]
    fn the_fastest_multiple_up_to_240() {
        for (asked, monitor) in [(30, 240), (60, 240), (75, 225), (90, 180), (100, 200), (120, 240), (144, 144), (165, 165), (240, 240), (500, 240), (0, 240)] {
            assert_eq!(fast_refresh(asked), monitor, "asked {asked}");
        }
    }
}
