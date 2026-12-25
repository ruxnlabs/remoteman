//! The engine: what is on the window now, what each command does to that, connecting, and the
//! session. The window is the viewer's shared one (crates/remoteman-viewer-app), which shows the
//! state this gives as JSON, the same document the Windows engine gives, and hands back what
//! people did as its commands. Everything here runs on the window's thread, in `tick` every
//! 16 ms; attempts to connect run on threads of their own and come back through a channel.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gpui::{App, DisplayId, Window, WindowBounds};
use remoteman_ui::window_placement::SavedWindowBounds;
use remoteman_core::{Chroma, Client, Codec, Display, Message, Mode, Placement, Side};
use remoteman_core::update::appimage::Updater;
use remoteman_core::update::{LINUX_VIEWER, Mode as UpdateMode, State as UpdateState};
use remoteman_gamepad::Pads;
use remoteman_viewer_app::{J, Notify, Platform};
use serde_json::{Value, json};

use crate::Args;
use crate::features::{FEATURES, NOT_YET};
use crate::nearby::Found;
use crate::input::STATE as STATE_INPUT;
use crate::present::{Presenter, SCREEN, Timing};
use crate::status::{self, Problem, Reach};
use crate::store::{self, Quality, SIZES, Store, WINDOW, host_part, key_words, os_name, when, with_port};
use crate::stream::{Request, Session};

/// A computer to connect to.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// `host:port`.
    pub address: String,
    pub name: String,
}

/// A password being tried on a locked computer.
pub struct Unlocking {
    /// The computer's key, which is what a kept password is filed under.
    pub computer: String,
    pub password: String,
    /// Keep it in the keyring if it gets this device in.
    pub remember: bool,
    /// It came from the keyring (so it is thrown away there if it is wrong).
    pub kept: bool,
}

#[derive(Clone, PartialEq)]
enum Screen {
    Computers,
    Connecting,
    Problem(Target, ProblemShown),
    Session,
    Settings,
    Computer(String),
}

/// A problem as the page shows it (`Problem` itself isn't `Clone`).
#[derive(Clone, PartialEq)]
struct ProblemShown {
    kind: &'static str,
    said: String,
}

impl From<&Problem> for ProblemShown {
    fn from(p: &Problem) -> Self {
        let (kind, said) = match p {
            Problem::Unreachable(d) => ("unreachable", d.as_str()),
            Problem::Asleep => ("asleep", ""),
            Problem::NotPaired => ("not-paired", ""),
            Problem::Changed => ("changed", ""),
            Problem::Refused(s) => ("refused", s.as_str()),
            Problem::LoggingIn(s) => ("logging-in", s.as_str()),
            Problem::Locked(s) => ("locked", s.as_str()),
            Problem::Ended(s) => ("ended", s.as_str()),
        };
        Self { kind, said: said.to_owned() }
    }
}

#[derive(Clone)]
enum Dialog {
    /// The computer's address; `waiting`: the host being paired with, while it is tried.
    Pair { waiting: Option<String>, problem: Option<String>, address: String },
    /// The code to compare while the computer's owner is asked about this device.
    Code { name: String, code: String, until: Instant },
    /// Paired: the connection that paired them is kept (`App::held`), and OK shows it.
    Paired { target: Target, key: String },
    /// The computer wants a code from an authenticator app; `left`: tries left after a wrong one.
    SecondFactor { name: String, left: Option<u32> },
    Forget(String),
    Address { address: String, problem: Option<String> },
    About,
}

/// What an attempt to connect is for.
#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Connect,
    Pair,
}

struct Attempt {
    id: u32,
    target: Target,
    purpose: Purpose,
}

/// The session, while there is one.
pub struct Live {
    pub session: Session,
    pub target: Target,
    pub sound_on: bool,
    pub clipboard_on: bool,
    pub mic_on: bool,
    pub camera_on: bool,
    pub placement: Placement,
    pub quality: Quality,
    /// The bitrate ceiling asked for, in Mbit/s (0: the computer's own choice).
    pub bitrate: u32,
    /// Pictures shown when it began, to tell whether it showed any.
    shown_before: u64,
    said_no_444: bool,
    /// HDR was asked for.
    hdr: bool,
    /// The picture's size the window was last given the shape of.
    fitted: Option<(u32, u32)>,
    /// Active Gaming Mode 2.0 override and pre-gaming restore snapshot.
    pub gaming: Option<crate::store::GamingSnapshot>,
}

impl Live {
    pub fn offers(&self, feature: &str) -> bool {
        self.session.offers(feature)
    }
}

/// The figures over the picture, as they were last second.
#[derive(Default, Clone)]
pub struct Figures {
    pub shown: u32,
    pub decoded: u32,
    pub decode_ms: f64,
    pub age_ms: f64,
    /// Of a frame's age when it arrives: the computer's share (capture to the network, as it
    /// says; 0 if it doesn't) and the network's.
    pub host_ms: f64,
    pub network_ms: f64,
    pub round_trip_ms: f64,
    pub megabits: f64,
    pub lost: u64,
    pub replaced: u32,
    pub decoder: String,
    pub wan: crate::status::WanTelemetry,
}

/// The monitor the window is on: its size in pixels, its scale and its refresh rate.
#[derive(Clone, Copy)]
pub struct Monitor {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub refresh: u32,
}

/// The bitrate steps of the session's slider, in Mbit/s (0: the computer's own choice, last).
pub const BITRATES: [u32; 15] = [5, 10, 15, 20, 25, 30, 40, 50, 60, 80, 100, 150, 300, 500, 0];
/// The bitrate ceilings a computer's settings offer, in Mbit/s (0: the computer's own choice).
const BITRATE_CHOICES: [u32; 7] = [0, 20, 50, 100, 150, 300, 500];

pub const PLACEMENT_NAMES: [(Placement, &str, &str); 4] = [
    (Placement::Extend, "Extra display", "Beside the computer's own displays, which stay on"),
    (Placement::Main, "Main display", "Its own displays stay on as secondary ones"),
    (Placement::Only, "Only display", "Its own screens turn off while you are connected"),
    (Placement::Mirror, "Mirror its main monitor", "The computer's own picture, at that monitor's size"),
];

const SIDES: [(Side, &str); 4] = [(Side::Right, "To the right"), (Side::Left, "To the left"), (Side::Above, "Above"), (Side::Below, "Below")];

const QUALITIES: [(Quality, &str); 4] = [
    (Quality::Automatic, "Automatic"),
    (Quality::Sharp, "Sharp text (4:4:4)"),
    (Quality::Hevc, "HEVC"),
    (Quality::Av1, "AV1"),
];

/// How many times a computer that says it is logging in is tried again before the person is
/// asked, and how long between.
const LOGGING_IN_TRIES: u32 = 10;
const LOGGING_IN_WAIT: Duration = Duration::from_secs(3);

/// How long a line of news stays.
const TOAST_FOR: Duration = Duration::from_secs(6);

pub fn placement_key(p: Placement) -> &'static str {
    crate::PLACEMENTS.iter().find(|x| x.0 == p).map_or("extend", |x| x.1)
}

/// A stream as the menus name it: `AV1, 10-bit`, `HEVC 4:4:4, 10-bit`.
pub fn mode_name(mode: &Mode) -> String {
    let codec = match mode.codec {
        Codec::Av1 => "AV1",
        Codec::Hevc => "HEVC",
    };
    let chroma = if mode.chroma == Chroma::C444 { " 4:4:4" } else { "" };
    format!("{codec}{chroma}, {}-bit", mode.depth)
}

pub struct Engine {
    pub args: Args,
    pub store: Store,
    screen: Screen,
    dialog: Option<Dialog>,
    pub live: Option<Live>,
    /// A session kept from pairing, until "Connect" shows it or the dialog is closed.
    held: Option<(Session, Target)>,
    attempt: Option<Attempt>,
    seq: u32,
    results: (mpsc::Sender<(u32, Result<Session, String>)>, mpsc::Receiver<(u32, Result<Session, String>)>),
    /// The code to compare while a computer's owner is asked about this device, and the
    /// seconds they have (set by the attempt that is running).
    pairing: Arc<Mutex<Option<(String, u32)>>>,
    pub nearby: Arc<Mutex<Vec<Found>>>,
    /// What is known of each computer, by address, from attempts in this run.
    reach: HashMap<String, Reach>,
    toast: Option<(String, Instant)>,
    effects: Vec<Value>,
    notify: Option<Arc<Notify>>,
    /// This AppImage's own updates, where it was opened from one.
    updater: Option<Updater>,
    /// The password typed for a locked computer, for the next try and no longer.
    unlock: Option<String>,
    unlocking: Option<Unlocking>,
    /// How many tries in a row a computer has answered that it is logging in, and when the next
    /// is due.
    logging_in: u32,
    retry_at: Option<Instant>,
    /// "Remember it" on the locked page, as it starts.
    remember: bool,
    /// The window is full screen, and is wanted so.
    pub fullscreen: bool,
    want_fullscreen: Option<bool>,
    /// Go back to full screen when the next session starts (it was left to reconnect).
    refull: bool,
    pub monitor: Monitor,
    /// The screen the picture is on is in HDR, by how many times brighter than its SDR white
    /// it goes (as the compositor says).
    screen_headroom: Option<f32>,
    pub figures: Figures,
    /// Pictures shown in all, and since the last second.
    pub shown_total: u64,
    shown_second: u32,
    last_second: Instant,
    /// With "The window's size": the display last asked of the computer, and the size the
    /// picture's place had at the last look.
    asked: Option<(u32, u32)>,
    /// For finding stalls: which stage of the picture's way has stopped, for how many seconds,
    /// whether the log has said so, and the loss reports counted so far.
    stall: (&'static str, u32, bool),
    reports: u32,
    wanted: (u32, u32),
    /// The window's size in the app's units, and the picture's place in pixels.
    pub window_size: (f32, f32),
    /// The placement from the command line, until another is chosen in the window.
    said_placement: Option<Placement>,
    /// How the last attempt or session ended, for `--quit-after`.
    ended: String,
    started: Instant,
    quit_said: bool,
    /// What the clipboard last held, to tell a copy here from the one before, and a mark of
    /// what last came from the computer, so that it isn't sent straight back.
    clipboard_seen: Option<u64>,
    from_computer: Option<u64>,
    /// A file chosen to send (or the folder for files from computers, while `picking_folder`),
    /// from the file chooser's thread: nothing if none was, or why no chooser was shown.
    chosen: (mpsc::Sender<Result<Option<PathBuf>, String>>, mpsc::Receiver<Result<Option<PathBuf>, String>>),
    picking_folder: bool,
    /// A computer being woken, and when it is tried.
    waking: Option<(String, Instant)>,
    dark: bool,
    changed: bool,
    /// What the picture's surface last said, and how many pictures it had put on the display.
    pub on_screen: crate::present::Shown,
    presented: u64,
    /// When the last `vsync_phase_v1` feedback datagram was sent (~250 ms cadence).
    last_vsync_report: Option<Instant>,
    /// The computer named on the command line, connected to at the first tick, once the
    /// monitor the window is on is known.
    first: Option<String>,
    /// Game controllers, read on a thread of their own (crates/remoteman-gamepad) from the
    /// first moment a session takes them until it ends.
    pads: Option<Arc<Pads<Client>>>,
}

/// Effective path RTT in microseconds for `client`, ignoring stale connect-burst P50 spikes on a
/// verified healthy LAN link while preserving real WAN P50 and sustained LAN congestion.
fn effective_rtt_us(client: &Client) -> u64 {
    let ws = client.wan_stats();
    let latest_us = client.latest_round_trip_us().map_or(0, u64::from);
    let min_us = if ws.rtt_min_us > 0 { ws.rtt_min_us } else { u64::from(client.stats().round_trip_us) };
    remoteman_core::wan_input::effective_rtt_us(min_us, ws.rtt_p50_us, latest_us)
}

impl Engine {
    pub fn new(args: Args) -> Self {
        let store = Store::load(&args.state);
        let said_placement = args.placement;
        Self {
            store,
            screen: Screen::Computers,
            dialog: None,
            live: None,
            held: None,
            attempt: None,
            seq: 0,
            results: mpsc::channel(),
            pairing: Arc::default(),
            nearby: Arc::default(),
            reach: HashMap::new(),
            toast: None,
            effects: Vec::new(),
            notify: None,
            updater: None,
            unlock: None,
            unlocking: None,
            logging_in: 0,
            retry_at: None,
            remember: true,
            fullscreen: false,
            want_fullscreen: None,
            refull: false,
            monitor: Monitor { width: 1920, height: 1080, scale: 1.0, refresh: 60 },
            figures: Figures::default(),
            shown_total: 0,
            shown_second: 0,
            last_second: Instant::now(),
            asked: None,
            stall: ("", 0, false),
            reports: 0,
            screen_headroom: None,
            wanted: (0, 0),
            window_size: (1180.0, 760.0),
            said_placement,
            ended: String::new(),
            started: Instant::now(),
            quit_said: false,
            clipboard_seen: None,
            from_computer: None,
            chosen: mpsc::channel(),
            picking_folder: false,
            waking: None,
            dark: false,
            changed: true,
            on_screen: Default::default(),
            presented: 0,
            last_vsync_report: None,
            first: None,
            pads: None,
            args,
        }
    }

    fn say(&self, line: &str) {
        eprintln!("remoteman: {line}");
    }

    pub fn toast(&mut self, text: &str) {
        self.say(&format!("news: {text}"));
        self.toast = Some((text.to_owned(), Instant::now()));
        self.changed = true;
    }

    fn wake_window(&self) {
        if let Some(n) = &self.notify {
            n();
        }
    }

    // ---- What is known ----

    pub fn name_of(&self, address: &str) -> String {
        self.store.find(address).map_or_else(|| host_part(address).to_owned(), |c| c.name.clone())
    }

    pub fn target_of(&self, address: &str) -> Target {
        Target { address: address.to_owned(), name: self.name_of(address) }
    }

    /// A paired computer seen on this network now: the sighting whose key is the start of
    /// the key this device has for it.
    fn seen(&self, address: &str) -> Option<Found> {
        let key = self.store.key(address)?.to_ascii_lowercase();
        self.nearby.lock().unwrap().iter().find(|f| !f.key.is_empty() && key.starts_with(&f.key)).cloned()
    }

    fn reach_of(&self, address: &str) -> Option<Reach> {
        if FEATURES.presence && self.seen(address).is_some() {
            return Some(Reach::Online);
        }
        self.reach.get(address).copied().filter(|r| FEATURES.presence || *r == Reach::Unreachable)
    }

    fn wakeable(&self, address: &str) -> bool {
        FEATURES.wake && self.store.find(address).is_some_and(|c| !c.cards.is_empty())
    }

    /// Remember the network cards of paired computers that are in sight, to wake them another
    /// day.
    fn remember_cards(&mut self) {
        let paired: Vec<String> = self.store.computers.iter().map(|c| c.address.clone()).collect();
        for address in paired {
            if let Some(found) = self.seen(&address).filter(|f| !f.cards.is_empty()) {
                let cards = found.cards.join(",");
                if self.store.find(&address).is_some_and(|c| c.cards != cards) {
                    self.store.update(&address, |c| c.cards = cards);
                }
            }
        }
    }

    /// How this display is to sit among a computer's own, and which stream to ask it for.
    fn choices(&self, address: &str) -> (Placement, Quality) {
        let (placement, quality) = match self.store.find(address) {
            Some(c) => (c.placement, c.quality),
            // Not in the list: a computer named on the command line gets the placement last
            // used, as it always has; one being paired starts as an extra display.
            None => (if self.args.host.is_some() { self.store.settings.placement } else { Placement::Extend }, self.store.settings.quality),
        };
        (self.said_placement.unwrap_or(placement), quality)
    }

    fn decoders(&self, quality: Quality) -> Vec<Mode> {
        quality.order(&self.args.decoders)
    }

    /// How many pixels the picture has to itself in the window, at this scale: all of it (the
    /// session's pill floats over the picture).
    fn picture_pixels(&self, scale: f32) -> (u32, u32) {
        // The window as it is: nothing makes it another size for a session, and a display asked
        // for at a size the window doesn't have is made twice (the second a moment later, when
        // the window is followed).
        let (w, h) = self.window_size;
        let pixels = |points: f32| (((points.max(1.0) * scale).round() as u32) & !1).clamp(320, 8192);
        (pixels(w), pixels(h))
    }

    /// The display to ask a computer for: this monitor's, unless the command line says
    /// otherwise, with fewer pixels if that was chosen for it.
    fn display_for(&self, address: Option<&str>, placement: Placement) -> Display {
        let m = self.monitor;
        let (mut w, mut h) = (m.width, m.height);
        // Up to 240, what the hosts send at most; without the match, 60.
        let refresh = if self.store.settings.match_refresh { m.refresh.clamp(30, 240) } else { 60 };
        if let Some((sw, sh)) = self.args.size {
            (w, h) = (sw, sh);
        }
        // (A computer not paired yet gets what a new one is given: the window's size.)
        let most = address.and_then(|a| self.store.find(a).map(|c| c.max_height)).unwrap_or(WINDOW);
        let (mut w, mut h, scale) = store::fit_lines(w, h, self.args.scale.unwrap_or(m.scale), most);
        if most == WINDOW && self.args.size.is_none() && placement != Placement::Mirror {
            (w, h) = self.picture_pixels(scale);
        }
        // HDR while the switch is on and the screen is in HDR; the computer then may send PQ.
        let headroom = self.screen_headroom.filter(|_| FEATURES.hdr && self.store.settings.hdr);
        Display { width: w & !1, height: h & !1, scale, refresh: self.args.refresh.unwrap_or(refresh), placement, hdr: headroom.is_some(), headroom: headroom.unwrap_or(0.0) }
    }

    // ---- Connecting ----

    /// Try to connect, off this thread; the answer comes to `tick`.
    fn start_attempt(&mut self, target: Target, purpose: Purpose) {
        self.seq = self.seq.wrapping_add(1);
        let id = self.seq;
        let (placement, quality) = self.choices(&target.address);
        let display = self.display_for(Some(&target.address), placement);
        self.asked = Some((display.width, display.height));
        *self.pairing.lock().unwrap() = None;
        let request = Request {
            host: target.address.clone(),
            state: self.args.state.clone(),
            pair: purpose == Purpose::Pair || self.args.pair,
            display,
            decoders: self.decoders(quality),
            // Held in the window, the pointer has no place of its own to wear the computer's:
            // the computer draws it into the picture.
            cursor: self.store.settings.input.draw_pointer && !self.store.settings.input.capture,
            unlock: self.unlock.take(),
            attach_only: self.store.find(&target.address).is_some_and(|c| c.attach_only),
            wan_relay: crate::relay_cmds::resolve_for(&self.store, &target.address, self.args.relay.as_ref()), expect_fingerprint: self.store.find(&target.address).and_then(|c| c.expect_fingerprint.clone()),
            folder: self.store.receive_folder(),
            pairing: self.pairing.clone(),
        };
        self.say(&format!("connecting to {} ({}x{} at {} Hz, {:?})", target.address, display.width, display.height, display.refresh, placement));
        let tx = self.results.0.clone();
        let notify = self.notify.clone();
        let started = std::thread::Builder::new().name("connect".into()).spawn(move || {
            let result = Session::start(request).map_err(|e| format!("{e:#}"));
            let _ = tx.send((id, result));
            if let Some(n) = notify {
                n();
            }
        });
        if let Err(e) = started {
            let _ = self.results.0.send((id, Err(format!("the connection attempt couldn't start: {e}"))));
        }
        self.attempt = Some(Attempt { id, target, purpose });
    }

    /// Stop waiting for the attempt under way.
    fn give_up(&mut self) {
        self.attempt = None;
        *self.pairing.lock().unwrap() = None;
        self.changed = true;
    }

    /// Connect to a computer: the connecting page, then its session or what went wrong.
    pub fn connect(&mut self, address: &str) {
        if self.live.is_some() {
            return;
        }
        let target = self.target_of(address);
        if SCREEN.lock().unwrap().is_none() {
            self.trouble(target, Problem::Refused("A Wayland session (with subsurfaces and viewporter) is required to show remote screens.".into()));
            return;
        }
        self.retry_at = None;
        self.screen = Screen::Connecting;
        self.start_attempt(target, Purpose::Connect);
        self.changed = true;
    }

    /// An attempt has an answer.
    fn answered(&mut self, id: u32, result: Result<Session, String>) {
        let Some(attempt) = self.attempt.take().filter(|a| a.id == id) else {
            // Nobody is waiting for this one any more.
            if let Ok(session) = result {
                drop(session);
            }
            return;
        };
        *self.pairing.lock().unwrap() = None;
        if matches!(self.dialog, Some(Dialog::Code { .. })) {
            self.dialog = None;
        }
        match (attempt.purpose, result) {
            (Purpose::Connect, Ok(session)) => self.enter(session, &attempt.target),
            (Purpose::Connect, Err(e)) => self.failed(&attempt.target, &e),
            (Purpose::Pair, Ok(session)) => {
                self.store.paired(&attempt.target.address, &session.client.host_name, &session.client.host_os);
                let target = self.target_of(&attempt.target.address);
                let key = self.store.key(&target.address).map(|k| key_words(&k, 8)).unwrap_or_default();
                self.held = Some((session, target.clone()));
                self.dialog = Some(Dialog::Paired { target, key });
            }
            (Purpose::Pair, Err(e)) => {
                let host = host_part(&attempt.target.address).to_owned();
                let text = match status::classify(&e) {
                    Problem::Unreachable(detail) => format!("{host} did not answer. {detail}."),
                    Problem::NotPaired => format!("{host} is not in pairing mode. Start pairing there and try again."),
                    Problem::Changed => format!("{host} is not the computer this device was paired with at that address. Forget that one first."),
                    Problem::Refused(said) => format!("{host} said: {said}"),
                    Problem::LoggingIn(_) => format!("{host} is logging its user in. Try again in a moment."),
                    Problem::Locked(_) => format!("{host} is locked. Unlock it there, or pair first and then connect to it."),
                    _ => e,
                };
                self.dialog = Some(Dialog::Pair { waiting: None, problem: Some(text), address: attempt.target.address });
            }
        }
        self.changed = true;
    }

    /// An attempt to connect came to nothing.
    fn failed(&mut self, target: &Target, error: &str) {
        self.say(&format!("couldn't connect: {error}"));
        self.ended = error.to_owned();
        if self.refull {
            self.refull = false;
            self.want_fullscreen = Some(false);
        }
        let problem = status::classify(error);
        if matches!(problem, Problem::Unreachable(_)) {
            self.reach.insert(target.address.clone(), Reach::Unreachable);
        }
        self.trouble(target.clone(), problem);
    }

    /// The page that says why there is no session, and what follows by itself: another try for
    /// a computer that is logging in, and a kept password for one that is locked.
    fn trouble(&mut self, target: Target, problem: Problem) {
        self.retry_at = None;
        match &problem {
            Problem::LoggingIn(_) => {
                self.logging_in += 1;
                if self.logging_in <= LOGGING_IN_TRIES {
                    self.retry_at = Some(Instant::now() + LOGGING_IN_WAIT);
                } else {
                    self.logging_in = 0;
                }
            }
            Problem::Locked(said) => {
                self.logging_in = 0;
                let computer = self.store.key(&target.address).unwrap_or_default();
                let tried = self.unlocking.take();
                if tried.as_ref().is_some_and(|t| t.kept) && said.to_ascii_lowercase().contains("not right") {
                    // The one kept is out of date.
                    crate::keyring::forget(&computer);
                }
                // Asked for the first time in this try: a password kept for this computer is
                // sent without anyone typing it.
                if let Some(password) = (tried.is_none() && !computer.is_empty()).then(|| crate::keyring::find(&computer)).flatten() {
                    self.say("unlocking with the password kept in the keyring");
                    self.unlock = Some(password.clone());
                    self.unlocking = Some(Unlocking { computer, password, remember: false, kept: true });
                    self.retry_at = Some(Instant::now());
                }
            }
            _ => self.logging_in = 0,
        }
        self.screen = Screen::Problem(target, ProblemShown::from(&problem));
        self.changed = true;
    }

    /// A session has started: show it.
    fn enter(&mut self, session: Session, target: &Target) {
        if SCREEN.lock().unwrap().is_none() {
            drop(session);
            self.trouble(target.clone(), Problem::Refused("A Wayland session (with subsurfaces and viewporter) is required to show remote screens.".into()));
            return;
        }
        let (placement, quality) = self.choices(&target.address);
        self.store.used(&target.address, &session.client.host_name, &session.client.host_os);
        self.store.update(&target.address, |c| (c.placement, c.quality) = (placement, quality));
        self.store.settings.placement = placement;
        self.store.save_settings();
        let _ = std::fs::write(self.args.state.join("last-host"), &target.address);
        self.reach.remove(&target.address);
        let name = self.name_of(&target.address);
        self.say(&format!("connected to {name} ({})", target.address));
        self.effects.push(json!({"do": "title", "text": format!("{name} — remoteman")}));
        // A computer that wants a code from an authenticator app says so through this, at once if
        // it already has: `tick` shows the dialog.
        let (asked, notify) = (session.shared.clone(), self.notify.clone());
        session.client.on_second_factor(move |left| {
            *asked.second_factor.lock().unwrap() = Some(left);
            if let Some(n) = &notify {
                n();
            }
        });
        let media = self.store.find(&target.address).map_or(self.store.settings.media, |c| c.media);
        // The bitrate ceiling chosen for this computer, if one was.
        let bitrate = self.store.find(&target.address).map_or(0, |c| c.bitrate);
        if bitrate > 0 && session.offers("configure") {
            session.client.send_message(Message::Configure { display: None, bitrate: Some(bitrate * 1_000_000), decoders: None, adapt: None, gaming: None });
        }
        // A computer that makes the picture smaller by itself is told if that isn't wanted.
        if session.offers("adapt") && self.store.find(&target.address).is_some_and(|c| !c.adapt) {
            session.client.send_message(Message::Configure { display: None, bitrate: None, decoders: None, adapt: Some(false), gaming: None });
        }
        let mut live = Live {
            session,
            target: Target { address: target.address.clone(), name },
            sound_on: false,
            clipboard_on: false,
            mic_on: false,
            camera_on: false,
            placement,
            quality,
            bitrate,
            shown_before: self.shown_total,
            said_no_444: false,
            fitted: None,
            hdr: self.display_for(Some(&target.address), placement).hdr,
            gaming: None,
        };
        // What this computer's sessions start with, as its settings say.
        if (self.store.settings.media.clipboard || media.clipboard) && live.offers("clipboard") {
            live.clipboard_on = true;
            live.session.share_clipboard(true);
            self.clipboard_seen = None;
        }
        if (self.args.sound || media.sound) && live.offers("sound") {
            match live.session.set_sound(true, self.args.sound_to.as_deref()) {
                Ok(()) => live.sound_on = true,
                Err(e) => self.toast(&format!("The sound can't be played here: {e:#}")),
            }
        }
        if (self.args.mic || media.microphone) && live.offers("mic") {
            match live.session.set_microphone(true, self.args.mic_from.as_deref()) {
                Ok(()) => live.mic_on = true,
                Err(e) => self.toast(&format!("The microphone can't be used: {e:#}")),
            }
        }
        if (self.args.camera || media.camera) && live.offers("camera") {
            live.session.set_camera(true, self.args.camera_from.as_deref());
            live.camera_on = true;
        }
        STATE_INPUT.lock().unwrap().target = Some(crate::input::Target {
            client: Arc::downgrade(&live.session.client),
            os: live.session.client.host_os.clone(),
            input: self.store.settings.input,
            shortcuts: self.store.settings.shortcuts,
        });
        self.live = Some(live);
        self.last_vsync_report = None;
        crate::input::reset_coalescer();
        self.ended.clear();
        self.screen = Screen::Session;
        if self.refull || self.store.settings.fullscreen {
            self.want_fullscreen = Some(true);
        }
        self.refull = false;
        self.changed = true;
    }

    /// End the session; false if there was none. `stay`: the window keeps full screen, because
    /// another session is about to start.
    fn end(&mut self, stay: bool) -> bool {
        let Some(live) = self.live.take() else { return false };
        // Every controller the computer was shown is gone, said while the connection is there.
        if let Some(pads) = self.pads.take() {
            pads.leave();
        }
        STATE_INPUT.lock().unwrap().target = None;
        *crate::present::LIGHT.lock().unwrap() = None;
        crate::input::reset_coalescer();
        crate::input::wake();
        self.last_vsync_report = None;
        let _ = live.session.set_sound(false, None);
        let _ = live.session.set_microphone(false, None);
        live.session.set_camera(false, None);
        drop(live);
        if stay {
            self.refull = self.fullscreen;
        } else if self.fullscreen {
            self.want_fullscreen = Some(false);
        }
        self.effects.push(json!({"do": "title", "text": "remoteman"}));
        self.screen = Screen::Computers;
        self.changed = true;
        true
    }

    /// End the session and go back to the list; `reason` is shown if there is one.
    pub fn stop(&mut self, reason: Option<&str>) {
        let shown = self.live.as_ref().is_some_and(|l| self.shown_total != l.shown_before);
        let target = self.live.as_ref().map(|l| l.target.clone());
        if !self.end(false) {
            return;
        }
        match (reason, target) {
            (Some(r), Some(target)) => {
                self.ended = r.to_owned();
                let why = r.strip_prefix("The connection ended: ").unwrap_or(r);
                self.trouble(target, status::ended(why, shown));
            }
            _ => self.ended.clear(),
        }
    }

    /// Start the session again, after a choice that the computer only takes at the start.
    fn reconnect(&mut self) {
        let Some(address) = self.live.as_ref().map(|l| l.target.address.clone()) else { return };
        if self.end(true) {
            self.connect(&address);
        }
    }

    // ---- Each second, and each tick ----

    /// What arrived from the computer: copies for this clipboard, files, word of what it offers.
    fn arrivals(&mut self, cx: &mut App) {
        let Some(live) = self.live.as_mut() else { return };
        let mut news: Vec<String> = Vec::new();
        if live.session.shared.features_changed.swap(false, Ordering::Relaxed) {
            if !live.offers("clipboard") {
                live.clipboard_on = false;
            }
            if live.sound_on && !live.offers("sound") {
                let _ = live.session.set_sound(false, None);
                live.sound_on = false;
            }
            if live.mic_on && !live.offers("mic") {
                let _ = live.session.set_microphone(false, None);
                live.mic_on = false;
            }
            self.changed = true;
        }
        let received = std::mem::take(&mut *live.session.shared.received.lock().unwrap());
        for (id, outcome) in received {
            live.session.client.send_message(Message::FileResult { id, ok: outcome.is_ok(), message: match &outcome { Ok(at) => at.display().to_string(), Err(why) => why.clone() } });
            news.push(match outcome {
                Ok(at) => format!("A file from the computer: {}", at.display()),
                Err(why) => format!("A file from the computer didn't arrive: {why}"),
            });
        }
        if let Some(why) = live.session.shared.camera_failed.lock().unwrap().take() {
            news.push(format!("The camera can't be used: {why}"));
            live.camera_on = false;
        }
        // Sharp text asked for, and the computer sends 4:2:0 all the same: say so, once.
        if let Some(mode) = live.session.shared.stream_mode.lock().unwrap().take() {
            let wanted = live.quality == Quality::Sharp && live.gaming.is_none() && self.args.decoders.iter().any(|m| m.chroma == Chroma::C444);
            if wanted && mode.chroma != Chroma::C444 && !live.said_no_444 {
                live.said_no_444 = true;
                news.push(format!("This computer can't send 4:4:4 for sharp text, so the picture is {}", mode_name(&mode)));
            }
        }
        let copies = std::mem::take(&mut *live.session.shared.copies.lock().unwrap());
        let results = std::mem::take(&mut *live.session.shared.results.lock().unwrap());
        // Only the newest copy matters.
        if let (Some((kind, bytes)), true) = (copies.into_iter().last(), live.clipboard_on) {
            self.from_computer = Some(mark_of(&kind, &bytes));
            if kind.starts_with("text/plain") {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                self.clipboard_seen = Some(mark_of("text/plain;charset=utf-8", text.as_bytes()));
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            } else if kind == "image/png" {
                self.clipboard_seen = Some(mark_of(&kind, &bytes));
                cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes)));
            }
        }
        for (ok, said) in results {
            news.push(if ok { format!("Sent: it is at {said}") } else { format!("The file wasn't taken: {said}") });
        }
        for n in news {
            self.toast(&n);
        }
    }

    /// This computer's clipboard, looked at: what is new on it goes to the computer while the
    /// clipboard is shared. What came from the computer is not sent back.
    fn clipboard(&mut self, cx: &mut App) {
        let Some(live) = self.live.as_ref().filter(|l| l.clipboard_on && l.offers("clipboard")) else { return };
        let Some(item) = cx.read_from_clipboard() else { return };
        let (kind, bytes) = match item.entries().first() {
            Some(gpui::ClipboardEntry::String(s)) => ("text/plain;charset=utf-8".to_owned(), s.text().as_bytes().to_vec()),
            Some(gpui::ClipboardEntry::Image(i)) if i.format == gpui::ImageFormat::Png => ("image/png".to_owned(), i.bytes.clone()),
            _ => return,
        };
        let mark = mark_of(&kind, &bytes);
        if self.clipboard_seen.replace(mark) == Some(mark) || self.from_computer == Some(mark) {
            return;
        }
        live.session.send_copy(&kind, bytes);
    }

    /// Once a second: the figures, the window's size for "The window's size", the log.
    fn second(&mut self) {
        let shown = std::mem::take(&mut self.shown_second);
        let Some(live) = self.live.as_ref() else { return };
        let s = &live.session.shared;
        let stats = live.session.client.stats();
        let wan = crate::status::WanTelemetry::from_wan_stats(&live.session.client.wan_stats());
        self.figures = Figures {
            shown,
            decoded: s.decoded.swap(0, Ordering::Relaxed),
            decode_ms: s.decode_us_max.swap(0, Ordering::Relaxed) as f64 / 1000.0,
            age_ms: s.age_us.load(Ordering::Relaxed) as f64 / 1000.0,
            host_ms: s.host_us.load(Ordering::Relaxed) as f64 / 1000.0,
            network_ms: {
                // The second's median age on arrival, less the computer's median.
                let mut ages = std::mem::take(&mut *s.arrival_ages.lock().unwrap());
                let middle = ages.len() / 2;
                let age = if ages.is_empty() { s.arrival_age_us.load(Ordering::Relaxed) as u32 } else { *ages.select_nth_unstable(middle).1 };
                age.saturating_sub(s.host_us.load(Ordering::Relaxed)) as f64 / 1000.0
            },
            round_trip_ms: stats.round_trip_us as f64 / 1000.0,
            megabits: s.bytes.swap(0, Ordering::Relaxed) as f64 * 8.0 / 1e6,
            lost: stats.lost as u64,
            replaced: s.replaced.load(Ordering::Relaxed),
            decoder: s.decoder.lock().unwrap().clone(),
            wan,
        };
        if self.args.quit_after.is_some() {
            let f = &self.figures;
            let split = if f.host_ms > 0.0 { format!(" (computer {:.1}, network {:.1})", f.host_ms, f.network_ms) } else { String::new() };
            let wan_line = f.wan.format_line();
            let wan_suffix = if wan_line.is_empty() { String::new() } else { format!(" | {wan_line}") };
            println!("{} | {} shown, {} decoded a second · {:.1} ms old{split} · decode up to {:.1} ms · on screen {:.1} ms after arriving | {} lost, {} replaced unseen · round trip {:.1} ms{wan_suffix}", f.decoder, f.shown, f.decoded, f.age_ms, f.decode_ms, self.on_screen.latency_us as f64 / 1000.0, f.lost, f.replaced, f.round_trip_ms);
        }
        // Where the picture stops, if it does: said once when a stage has given nothing for three
        // seconds, and once when pictures are back. (A desktop where nothing moves sends nothing,
        // which reads as "no frames from the computer".)
        let (handed, fed, pictures) = (s.handed.swap(0, Ordering::Relaxed), s.fed.swap(0, Ordering::Relaxed), s.pictures.swap(0, Ordering::Relaxed));
        let gap_ms = s.frame_gap_max.swap(0, Ordering::Relaxed) / 1000;
        let reports = stats.keyframe_requests.saturating_sub(std::mem::replace(&mut self.reports, stats.keyframe_requests));
        let stage = if handed == 0 && reports > 0 {
            "frames arrive but lean on lost ones, and the computer hasn't sent a whole one"
        } else if handed == 0 {
            "no frames from the computer"
        } else if fed == 0 {
            "frames wait for the decoder, which is taking none"
        } else if pictures == 0 {
            "the decoder takes frames and gives no pictures"
        } else if shown == 0 {
            "pictures are decoded and the desktop shows none"
        } else {
            ""
        };
        let line = format!("{handed} frames, {fed} to the decoder, {pictures} pictures, {shown} shown in the last second; {reports} loss reports, {} lost in all, longest wait between frames {gap_ms} ms, round trip {:.1} ms", stats.lost, stats.round_trip_us as f64 / 1000.0);
        if stage != self.stall.0 {
            if self.stall.2 {
                self.say(&format!("stall over after {} s ({}): {line}", self.stall.1, self.stall.0));
            }
            self.stall = (stage, 0, false);
        } else if !stage.is_empty() {
            self.stall.1 += 1;
            if self.stall.1 == 3 {
                self.stall.2 = true;
                self.say(&format!("stall: {stage}: {line}"));
            }
        }
        self.follow_window();
        self.follow_hdr();
        self.changed = true;
    }

    /// When whether HDR is wanted changes in a session (the switch, the screen's HDR, the
    /// window taken to another screen), the computer is asked again, and its picture starts
    /// afresh; one that can't change during a session sends it from the next.
    fn follow_hdr(&mut self) {
        let Some(live) = self.live.as_ref() else { return };
        let (address, placement) = (live.target.address.clone(), live.placement);
        let mut display = self.display_for(Some(&address), placement);
        let Some(live) = self.live.as_mut() else { return };
        if display.hdr == live.hdr {
            return;
        }
        live.hdr = display.hdr;
        if !live.offers("hdr") {
            return;
        }
        if !live.offers("configure") {
            self.say(&format!("HDR {}: from the next session (this computer can't change its picture during one)", if display.hdr { "on" } else { "off" }));
            return;
        }
        if let Some((w, h)) = self.asked {
            (display.width, display.height) = (w, h);
        }
        let decoders = if let Some(g) = live.gaming.as_mut() {
            if let Some(restore) = g.restore_display.as_mut() {
                restore.hdr = display.hdr;
                restore.headroom = display.headroom;
            }
            if g.downscaled.is_some() {
                display.scale = 1.0;
            }
            Some(remoteman_core::wan_input::GamingModePolicy::prioritize_decoders(
                &self.args.decoders,
                display.hdr,
                true,
            ))
        } else {
            None
        };
        self.say(&format!("HDR {} asked for (headroom {:.1})", if display.hdr { "on" } else { "off" }, display.headroom));
        if let Some(live) = self.live.as_ref() {
            live.session.client.send_message(Message::Configure { display: Some(display), bitrate: None, decoders, adapt: None, gaming: None });
        }
    }

    /// The window in the picture's shape, so it has no black bars: once for each size of
    /// picture, keeping the window's width (narrower if the screen is too short for that), and
    /// not when maximized or full screen, or when the picture follows the window anyway.
    fn fit_window(&mut self, window: &mut Window, cx: &App, frame: (f32, f32)) {
        let Some(live) = self.live.as_mut() else { return };
        if live.gaming.is_some() {
            return;
        }
        let Some((pw, ph, _)) = *live.session.shared.format.lock().unwrap() else { return };
        if pw == 0 || ph == 0 || live.fitted == Some((pw, ph)) {
            return;
        }
        live.fitted = Some((pw, ph));
        let most = self.store.find(&live.target.address).map_or(0, |c| c.max_height);
        if most == WINDOW || window.is_maximized() || window.is_fullscreen() {
            self.say(&format!("window: not fitted to the picture (follows the window: {}, maximized: {}, full screen: {})", most == WINDOW, window.is_maximized(), window.is_fullscreen()));
            return;
        }
        let (mut w, _) = self.window_size;
        let mut h = w * ph as f32 / pw as f32;
        if let Some(d) = window.display(cx) {
            let room = f32::from(d.bounds().size.height) * 0.9 - frame.1;
            if h > room {
                h = room;
                w = h * pw as f32 / ph as f32;
            }
        }
        let to = ((w + frame.0).round(), (h + frame.1).round());
        self.say(&format!("window: {:.0}x{:.0} for a picture of {pw}x{ph} (it was {:.0}x{:.0}, frame {:?})", to.0, to.1, self.window_size.0, self.window_size.1, frame));
        window.resize(gpui::size(gpui::px(to.0), gpui::px(to.1)));
    }

    /// While connected: when the display to ask this computer for is another than the one
    /// asked for, and has been the same for a second, the computer is asked for it. With "The
    /// window's size" that is a window that changed size and is still again; with the other
    /// sizes, another size picked for this computer (in its settings or the session's Picture
    /// menu), or the window taken to another screen.
    fn follow_window(&mut self) {
        let Some(live) = self.live.as_ref() else { return };
        let address = live.target.address.clone();
        if self.args.size.is_some()
            || live.placement == Placement::Mirror
            || !live.offers("configure")
            || live.gaming.as_ref().is_some_and(|g| g.downscaled.is_some())
        {
            return;
        }
        let display = self.display_for(Some(&address), live.placement);
        let now = (display.width, display.height);
        let Some(asked) = self.asked else {
            self.asked = Some(now);
            return;
        };
        if now != asked && std::mem::replace(&mut self.wanted, now) == now {
            self.asked = Some(now);
            self.say(&format!("asking for a display of {} x {}", now.0, now.1));
            if let Some(live) = self.live.as_ref() {
                live.session.client.send_message(Message::Configure { display: Some(display), bitrate: None, decoders: None, adapt: None, gaming: None });
            }
        }
    }

    /// Pictures were put on the display (as the picture's surface heard).
    pub fn pictures_shown(&mut self, count: u64) {
        if count == 0 {
            return;
        }
        self.shown_total += count;
        self.shown_second += count as u32;
        // A picture: whatever the computer was doing before it let this device in is over, and
        // a password that got this device in is one worth keeping, if that was asked.
        self.logging_in = 0;
        if let Some(used) = self.unlocking.take()
            && used.remember
            && !used.kept
        {
            let name = self.live.as_ref().map(|l| l.target.name.clone()).unwrap_or_default();
            let done = crate::keyring::keep(&used.computer, &name, &used.password);
            self.say(&format!("password kept in the keyring: {done}"));
        }
    }

    /// This AppImage's updates, for the settings page; `null` where it wasn't opened from one.
    fn updates(&self) -> Value {
        let Some(u) = &self.updater else { return Value::Null };
        let st = u.status();
        let (failed, downloading) = (matches!(st.state, UpdateState::Failed(_)), matches!(st.state, UpdateState::Downloading(_)));
        json!({
            "version": st.this.to_string(), "words": sentence(&st.words()), "mode": st.mode.as_str(), "auto": st.mode == UpdateMode::Install && st.can_install(),
            "can": st.can_install(), "why": st.appimage.as_ref().err().map(|w| sentence(w)), "where": st.appimage.as_ref().ok().map(|p| p.display().to_string()),
            "newer": st.newer.as_ref().map(|v| v.to_string()), "ready": st.ready.as_ref().map(|v| v.to_string()), "busy": st.busy(), "failed": failed, "downloading": downloading,
            "live": self.live.is_some(),
        })
    }

    /// Start the version an update put in place of this AppImage, and leave. Not during a
    /// session: it would end it.
    fn restart_into_update(&mut self) {
        if self.live.is_some() {
            self.toast("The viewer restarts into the new version once this session ends.");
            return;
        }
        let Some(mut command) = self.updater.as_ref().and_then(Updater::restart_command) else { return };
        match command.spawn() {
            Ok(_) => {
                self.say("updates: restarting into the new version");
                self.effects.push(json!({"do": "quit"}));
            }
            Err(e) => self.toast(&format!("The new version couldn't be started: {e}")),
        }
    }

    fn quit_after(&mut self) {
        let Some(secs) = self.args.quit_after else { return };
        if self.quit_said || self.started.elapsed() < Duration::from_secs(secs as u64) {
            return;
        }
        self.quit_said = true;
        let lost = self.live.as_ref().map(|l| l.session.client.stats().lost);
        println!("pictures shown {}; frames lost {:?}; ended with: {}", self.shown_total, lost, self.ended);
        self.stop(None);
        self.effects.push(json!({"do": "quit"}));
        self.changed = true;
    }

    // ---- The state ----

    fn options(&self, choice: &str, address: Option<&str>) -> Value {
        let full = self.args.decoders.iter().any(|m| m.chroma == Chroma::C444);
        let decodes = |codec: Codec| self.args.decoders.iter().any(|m| m.codec == codec && m.chroma == Chroma::C420);
        let qualities: Vec<(String, bool)> = QUALITIES
            .iter()
            .map(|(q, n)| {
                let on = match q {
                    Quality::Automatic => true,
                    Quality::Sharp => full,
                    Quality::Hevc => decodes(Codec::Hevc),
                    Quality::Av1 => decodes(Codec::Av1),
                };
                ((*n).to_owned(), on)
            })
            .collect();
        let a = address.unwrap_or("");
        let c = self.store.find(a);
        let st = &self.store.settings;
        let (list, at): (Vec<(String, bool)>, usize) = match choice {
            "controls" => (vec![("Always show, as a pill over the picture".into(), true), ("Show when the pointer is at the top".into(), true)], st.hover_bar as usize),
            "default-quality" => (qualities, QUALITIES.iter().position(|q| q.0 == st.quality).unwrap_or(0)),
            "scroll" => (vec![("Same as this computer".into(), true), ("Reversed".into(), true)], st.input.scroll_reversed as usize),
            "windows-key" => (
                store::Stand::ALL.iter().map(|s| (if s.2.is_empty() { "Super".to_owned() } else { s.2.to_owned() }, true)).collect(),
                store::Stand::ALL.iter().position(|s| s.0 == st.input.super_key).unwrap_or(0),
            ),
            "pointer" => (vec![("Follows this pointer".into(), true), ("Captured".into(), true)], st.input.capture as usize),
            "picture-timing" => (vec![("Vsync".into(), true), ("Vsync off (may tear)".into(), true)], (st.timing == Timing::Immediate) as usize),
            "theme" => (store::Look::THEMES.iter().map(|t| (t.1.to_owned(), true)).collect(), st.look.theme),
            "backdrop" => (store::Look::BACKDROPS.iter().map(|b| (b.1.to_owned(), true)).collect(), st.look.backdrop),
            "accent" => (store::Look::ACCENTS.iter().map(|a| (a.1.to_owned(), true)).collect(), st.look.accent),
            "placement" => {
                let now = c.map_or(Placement::Extend, |c| c.placement);
                (PLACEMENT_NAMES.iter().map(|p| (p.1.to_owned(), p.0 != Placement::Mirror || FEATURES.mirror)).collect(), PLACEMENT_NAMES.iter().position(|p| p.0 == now).unwrap_or(0))
            }
            "quality" => {
                let now = c.map_or(Quality::Automatic, |c| c.quality);
                (qualities, QUALITIES.iter().position(|q| q.0 == now).unwrap_or(0))
            }
            "size" => {
                let now = c.map_or(0, |c| c.max_height);
                (SIZES.iter().map(|s| (s.1.to_owned(), true)).collect(), SIZES.iter().position(|s| s.0 == now).unwrap_or(0))
            }
            "side" => {
                let now = c.map_or(Side::Right, |c| c.second_side);
                (SIDES.iter().map(|s| (s.1.to_owned(), true)).collect(), SIDES.iter().position(|s| s.0 == now).unwrap_or(0))
            }
            "way-in" => (vec![("The computer decides".into(), true), ("Only a session that is already running".into(), true)], c.is_some_and(|c| c.attach_only) as usize),
            "bitrate" => {
                let now = c.map_or(0, |c| c.bitrate);
                let name = |m: &u32| if *m == 0 { "Automatic".to_owned() } else { format!("{m} Mb/s") };
                let mut list: Vec<(String, bool)> = BITRATE_CHOICES.iter().map(|m| (name(m), true)).collect();
                let at = BITRATE_CHOICES.iter().position(|m| *m == now).unwrap_or_else(|| {
                    list.push((name(&now), true));
                    list.len() - 1
                });
                (list, at)
            }
            _ => (Vec::new(), 0),
        };
        json!({"items": list.iter().map(|(t, on)| json!({"text": t, "on": on})).collect::<Vec<_>>(), "at": at})
    }

    fn choose(&mut self, choice: &str, n: usize, address: Option<String>) {
        let a = address.clone().unwrap_or_default();
        match choice {
            "controls" => {
                self.store.settings.hover_bar = n == 1;
                self.store.save_settings();
            }
            "default-quality" => {
                self.store.settings.quality = QUALITIES[n.min(QUALITIES.len() - 1)].0;
                self.store.save_settings();
            }
            "scroll" => {
                self.store.settings.input.scroll_reversed = n == 1;
                self.store.save_settings();
            }
            "windows-key" => {
                self.store.settings.input.super_key = store::Stand::ALL[n.min(3)].0;
                self.store.save_settings();
            }
            "pointer" => {
                self.store.settings.input.capture = n == 1;
                self.store.save_settings();
            }
            "picture-timing" => {
                self.store.settings.timing = if n == 1 { Timing::Immediate } else { Timing::Vsync };
                self.store.save_settings();
            }
            "theme" | "backdrop" | "accent" => {
                let look = &mut self.store.settings.look;
                match choice {
                    "theme" => look.theme = n.min(store::Look::THEMES.len() - 1),
                    "backdrop" => look.backdrop = n.min(store::Look::BACKDROPS.len() - 1),
                    _ => look.accent = n.min(store::Look::ACCENTS.len() - 1),
                }
                self.store.save_settings();
            }
            "placement" => {
                self.store.update(&a, |c| c.placement = PLACEMENT_NAMES[n.min(3)].0);
                self.said_placement = None;
                if self.live.as_ref().is_some_and(|l| l.target.address == a) {
                    self.reconnect();
                }
            }
            "quality" => {
                self.store.update(&a, |c| c.quality = QUALITIES[n.min(QUALITIES.len() - 1)].0);
                if self.live.as_ref().is_some_and(|l| l.target.address == a) {
                    self.reconnect();
                }
            }
            "size" => self.store.update(&a, |c| c.max_height = SIZES[n.min(SIZES.len() - 1)].0),
            "side" => self.store.update(&a, |c| c.second_side = SIDES[n.min(3)].0),
            "way-in" => self.store.update(&a, |c| c.attach_only = n == 1),
            "bitrate" => {
                if let Some(megabits) = BITRATE_CHOICES.get(n).copied() {
                    self.store.update(&a, |c| c.bitrate = megabits);
                    if self.live.as_ref().is_some_and(|l| l.target.address == a) {
                        self.set_bitrate(megabits);
                    }
                }
            }
            _ => {}
        }
    }

    /// A ceiling for the picture's bitrate, for this session (0: the computer's own choice).
    pub fn set_bitrate(&mut self, megabits: u32) {
        let Some(live) = self.live.as_mut() else { return };
        live.bitrate = megabits;
        let wire_bps = match live.gaming.as_mut() {
            Some(g) => {
                let capped = if megabits > 0 { megabits.saturating_mul(1_000_000).min(g.ceiling_bps) } else { g.ceiling_bps };
                g.active_bitrate_bps = capped;
                capped
            }
            None => megabits.saturating_mul(1_000_000),
        };
        if live.offers("configure") {
            live.session.client.send_message(Message::Configure { display: None, bitrate: Some(wire_bps), decoders: None, adapt: None, gaming: None });
        }
        let address = live.target.address.clone();
        self.store.update(&address, |c| c.bitrate = megabits);
    }

    /// Toggle live Gaming Mode 2.0 on or off for the active session, using
    /// `remoteman_core::wan_input::compute_gaming_plan` on enable and restoring the original
    /// display geometry, bitrate cap, and decoder list on disable.
    pub fn toggle_gaming_mode(&mut self) {
        if self.live.as_ref().is_some_and(|l| l.gaming.is_some()) {
            let Some(live) = self.live.as_mut() else { return };
            let Some(snapshot) = live.gaming.take() else { return };
            if let Some(d) = snapshot.restore_display {
                self.asked = Some((d.width, d.height));
                self.wanted = (d.width, d.height);
            }
            let msg = store::build_gaming_restore(snapshot, live.bitrate);
            live.session.client.send_message(msg);
            self.say("Gaming Mode off: restored previous picture settings");
            return;
        }

        let Some((address, placement, quality, user_bitrate, hdr, stream_format, rtt_us, offers_configure)) = self.live.as_ref().map(|l| {
            (
                l.target.address.clone(),
                l.placement,
                l.quality,
                l.bitrate,
                l.hdr || crate::present::LIGHT.lock().unwrap().is_some(),
                *l.session.shared.format.lock().unwrap(),
                effective_rtt_us(&l.session.client),
                l.offers("configure"),
            )
        }) else {
            return;
        };
        if !offers_configure {
            self.toast("This computer can't switch to Gaming Mode during a session.");
            return;
        }
        let mut base_display = self.display_for(Some(&address), placement);
        if let Some((aw, ah)) = self.asked {
            base_display.width = aw;
            base_display.height = ah;
        }
        let original_decoders = self.decoders(quality);
        let Some((msg, snapshot)) = store::build_gaming_enable(
            base_display,
            stream_format,
            rtt_us,
            user_bitrate,
            &self.args.decoders,
            original_decoders,
            hdr,
        ) else {
            self.toast("Gaming Mode needs a 4:2:0 decoder.");
            return;
        };
        if let Some((dw, dh)) = snapshot.downscaled {
            self.asked = Some((dw, dh));
            self.wanted = (dw, dh);
        }
        let downscale_note = match snapshot.downscaled {
            Some((dw, dh)) => format!(", {dw}x{dh}"),
            None => String::new(),
        };
        let target_mbps = snapshot.active_bitrate_bps as f64 / 1e6;
        if let Some(live) = self.live.as_mut() {
            live.session.client.send_message(msg);
            live.gaming = Some(snapshot);
        }
        self.say(&format!("Gaming Mode on (up to {target_mbps:.0} Mb/s{downscale_note}, rtt {:.1} ms)", rtt_us as f64 / 1000.0));
    }

    /// Periodically (~every 250 ms) project the most recent Wayland scanout / frame callback
    /// timestamp onto the host session clock and send a `VsyncDatagram` (`vsync_phase_v1`).
    fn maybe_report_vsync_phase(&mut self) {
        if self.screen != Screen::Session {
            return;
        }
        if self.last_vsync_report.is_some_and(|t| t.elapsed() < crate::present::VSYNC_REPORT_INTERVAL) {
            return;
        }
        let Some(live) = self.live.as_ref() else { return };
        if !live.session.client.host_has_vsync_phase() || self.on_screen.last_presented_us <= 0 {
            return;
        }
        let now_mono_us = crate::monotonic_us();
        let Some(host_now_us) = client_host_clock_us(&live.session.client) else { return };
        let Some((next_vsync_host_us, period_us)) = crate::present::compute_vsync_phase(
            self.on_screen.last_presented_us,
            now_mono_us,
            self.on_screen.refresh_ns,
            self.monitor.refresh,
            host_now_us,
        ) else {
            return;
        };
        if live.session.client.send_vsync_phase(next_vsync_host_us, period_us, crate::present::VSYNC_PHASE_MARGIN_US) {
            self.last_vsync_report = Some(Instant::now());
        }
    }

    pub fn state(&mut self) -> Value {
        let screen = match &self.screen {
            Screen::Computers => json!({"kind": "computers"}),
            Screen::Connecting => {
                let target = self.attempt.as_ref().map(|a| a.target.clone());
                json!({"kind": "connecting", "name": target.as_ref().map(|t| t.name.clone()), "address": target.map(|t| t.address)})
            }
            Screen::Problem(t, p) => json!({"kind": "problem", "name": t.name, "address": t.address, "problem": {"kind": p.kind, "said": p.said}, "retrying": self.retry_at.is_some()}),
            Screen::Session => json!({"kind": "session"}),
            Screen::Settings => json!({"kind": "settings"}),
            Screen::Computer(a) => json!({"kind": "computer", "address": a}),
        };
        let dialog = self.dialog.as_ref().map(|d| match d {
            Dialog::Pair { waiting, problem, address } => json!({"kind": "pair", "waiting": waiting, "problem": problem, "address": address}),
            Dialog::Code { name, code, until } => json!({"kind": "code", "name": name, "code": code, "seconds": until.saturating_duration_since(Instant::now()).as_secs()}),
            Dialog::SecondFactor { name, left } => json!({"kind": "second-factor", "name": name, "problem": left.map(|n| format!("That code didn't work ({n} {} left)", if n == 1 { "try" } else { "tries" })).unwrap_or_default()}),
            Dialog::Paired { target, key } => json!({"kind": "paired", "name": target.name, "address": target.address, "key": key}),
            Dialog::Forget(a) => json!({"kind": "forget", "address": a, "name": self.name_of(a)}),
            Dialog::Address { address, problem } => json!({"kind": "address", "address": address, "problem": problem}),
            Dialog::About => json!({"kind": "about", "version": env!("CARGO_PKG_VERSION")}),
        });
        let computers: Vec<Value> = self
            .store
            .computers
            .iter()
            .map(|c| {
                json!({
                    "address": c.address, "short": short(&c.address), "name": c.name, "os": c.os, "os_name": os_name(&c.os),
                    "last": if c.used > 0 { when(c.used) } else { String::new() },
                    "paired": if c.paired > 0 { when(c.paired) } else { String::new() },
                    "reach": reach_word(self.reach_of(&c.address)),
                    "key": self.store.key(&c.address).map(|k| key_words(&k, 4)).unwrap_or_default(), "full_key": self.store.key(&c.address).unwrap_or_default(), "relay": crate::relay_cmds::computer_json(c),
                    "placement": placement_key(c.placement), "sound": c.media.sound, "clipboard": c.media.clipboard,
                    "connected": self.live.as_ref().is_some_and(|l| l.target.address == c.address),
                    "seen": self.seen(&c.address).is_some(), "wakeable": self.wakeable(&c.address), "wake": !c.cards.is_empty(), "cards": c.cards,
                })
            })
            .collect();
        // Computers running remoteman on this network that this device isn't paired with.
        let nearby: Vec<Value> = {
            let found = crate::nearby::computers_found(&self.nearby.lock().unwrap());
            found
                .iter()
                .filter(|f| !self.store.computers.iter().any(|c| self.store.key(&c.address).is_some_and(|k| !f.key.is_empty() && k.to_ascii_lowercase().starts_with(&f.key))))
                .map(|f| json!({"name": f.name, "address": f.address, "short": short(&f.address), "os": f.os, "os_name": os_name(&f.os)}))
                .collect()
        };
        let st = &self.store.settings;
        let settings = json!({
            "match_refresh": st.match_refresh, "ctrl_as_command": st.input.ctrl_as_command, "shortcuts": st.shortcuts,
            "sound": st.media.sound, "clipboard": st.media.clipboard, "figures": st.figures, "fullscreen": st.fullscreen,
            "hover_bar": st.hover_bar, "capture": st.input.capture, "scroll_reversed": st.input.scroll_reversed,
            "hdr": st.hdr, "variable_refresh": st.variable_refresh, "picture_timing": self.options("picture-timing", None),
            "theme": self.options("theme", None), "backdrop": self.options("backdrop", None), "accent": self.options("accent", None),
            // The look as the window takes it (`remoteman_ui`'s keys).
            "look": {"theme": store::Look::THEMES[st.look.theme].0, "backdrop": store::Look::BACKDROPS[st.look.backdrop].0, "accent": store::Look::ACCENTS[st.look.accent].0},
            "folder": self.store.receive_folder().display().to_string(),
            "controls": self.options("controls", None), "default_quality": self.options("default-quality", None),
            "scroll": self.options("scroll", None), "windows_key": self.options("windows-key", None), "pointer": self.options("pointer", None),
            "touch": st.input.touch, "gamepad": st.input.gamepad, "allow_microphone": st.media.microphone, "allow_camera": st.media.camera,
            "updates": self.updates(), "relay": crate::relay_cmds::settings_json(&st.relay),
        });
        let address = match &self.screen {
            Screen::Computer(a) => Some(a.clone()),
            _ => self.live.as_ref().map(|l| l.target.address.clone()),
        };
        let computer = address.map(|a| {
            json!({
                "address": a,
                "placement": self.options("placement", Some(&a)), "quality": self.options("quality", Some(&a)),
                "bitrate": self.options("bitrate", Some(&a)), "size": self.options("size", Some(&a)),
                "side": self.options("side", Some(&a)), "way_in": self.options("way-in", Some(&a)),
            })
        });
        let session = self.live.as_ref().map(|l| {
            let f = &self.figures;
            let quality = l.quality.key();
            json!({
                "address": l.target.address, "name": l.target.name, "os": l.session.client.host_os, "features": *l.session.shared.features.lock().unwrap(),
                "view_only": !l.offers("input"), "draws_pointer": self.store.settings.input.draw_pointer,
                "captured": crate::input::CAPTURED.load(Ordering::Relaxed), "released": crate::input::RELEASED.load(Ordering::Relaxed),
                "placement": placement_key(l.placement), "quality": quality, "bitrate": l.bitrate,
                "size": self.store.find(&l.target.address).and_then(|c| SIZES.iter().position(|s| s.0 == c.max_height)).unwrap_or(0),
                "size_can": self.args.size.is_none() && l.placement != Placement::Mirror && l.offers("configure"),
                "adapt": self.store.find(&l.target.address).is_none_or(|c| c.adapt), "adapt_can": l.offers("adapt"),
                "gaming_mode": l.gaming.is_some(),
                "gaming_can": l.offers("configure") && self.args.decoders.iter().any(|m| m.chroma == Chroma::C420),
                "bitrate_step": BITRATES.iter().position(|b| *b == l.bitrate).unwrap_or(BITRATES.len() - 1),
                "sound": l.sound_on, "clipboard": l.clipboard_on, "second": false, "mic": l.mic_on, "camera": l.camera_on,
                "mic_can": l.offers("mic"), "camera_can": l.offers("camera"),
                "format": *l.session.shared.format.lock().unwrap(),
                "shown": self.shown_total != l.shown_before,
                "figures": {"path": l.session.client.connection_path().as_str(), "latency_ms": self.on_screen.latency_us as f64 / 1000.0, "zero_copy": self.on_screen.zero_copy, "refresh": self.monitor.refresh, "timing": self.store.settings.timing.key(), "hdr": crate::present::LIGHT.lock().unwrap().is_some(), "shown": f.shown, "decoded": f.decoded, "decode_ms": f.decode_ms, "age_ms": f.age_ms, "host_ms": f.host_ms, "network_ms": f.network_ms, "round_trip_ms": f.round_trip_ms, "megabits": f.megabits, "lost": f.lost, "replaced": f.replaced, "decoder": f.decoder, "rtt_p95_ms": f.wan.rtt_p95_ms(), "rtt_jitter_ms": f.wan.rtt_jitter_ms(), "mtu": f.wan.max_datagram_size, "fec_repaired": f.wan.repaired, "nack_repaired": f.wan.nack_repaired, "reorder_saved": f.wan.reorder_saved, "freeze_ms_total": f.wan.freeze_ms_total, "wan_line": f.wan.format_line()},
            })
        });
        let decodes = |codec: Codec| self.args.decoders.iter().any(|m| m.codec == codec && m.chroma == Chroma::C420);
        let toast = self.toast.as_ref().filter(|t| t.1.elapsed() < TOAST_FOR).map(|t| t.0.clone());
        json!({
            "screen": screen,
            "dialog": dialog,
            "computers": computers,
            "nearby": nearby,
            "settings": settings,
            "computer": computer,
            "session": session,
            "fullscreen": self.fullscreen,
            "monitor": [self.monitor.width, self.monitor.height, self.monitor.refresh],
            "bitrates": BITRATES,
            "captured": false,
            "toast": toast,
            "remember": self.remember,
            "decodes": {"av1": decodes(Codec::Av1), "hevc": decodes(Codec::Hevc), "hevc444": self.args.decoders.iter().any(|m| m.chroma == Chroma::C444)},
            "features": {
                "discovery": FEATURES.discovery, "presence": FEATURES.presence, "wake": FEATURES.wake, "pairing_code": FEATURES.pairing_code,
                "sound": FEATURES.sound, "microphone": FEATURES.microphone, "camera": FEATURES.camera, "clipboard": FEATURES.clipboard,
                "files": FEATURES.files, "folder_choice": FEATURES.receive_files, "hdr": FEATURES.hdr, "variable_refresh": true,
                "refresh_choice": FEATURES.refresh_choice, "follow_window": true, "sharp_text": true,
                "pointer_capture": FEATURES.pointer_capture, "ctrl_as_command": true, "scroll_direction": FEATURES.scroll_direction,
                "touch": FEATURES.touch, "gamepad": FEATURES.gamepad, "system_shortcuts": true, "key_mapping": FEATURES.key_mapping,
                "release_shortcut": FEATURES.release_shortcut, "second_display": false, "mirror": FEATURES.mirror, "way_in": FEATURES.way_in,
            },
            "not_yet": NOT_YET,
            "effects": std::mem::take(&mut self.effects),
        })
    }

    // ---- Commands ----

    pub fn command(&mut self, v: &Value) -> bool {
        let s = |k: &str| v.s(k).to_owned();
        let address = || v.get("address").and_then(Value::as_str).map(str::to_owned);
        self.changed = true;
        match v.s("do") {
            "back" => {
                self.retry_at = None;
                self.screen = Screen::Computers;
            }
            "settings" => self.screen = Screen::Settings,
            "update-check" => {
                if let Some(u) = &self.updater {
                    u.check();
                }
            }
            "update-install" => {
                if let Some(u) = &self.updater {
                    u.install();
                }
            }
            "update-auto" => {
                if let Some(u) = &self.updater {
                    let on = u.status().mode != UpdateMode::Install;
                    if let Err(e) = u.set_mode(if on { UpdateMode::Install } else { UpdateMode::Check }) {
                        self.toast(&format!("The choice couldn't be kept: {e}"));
                    }
                }
            }
            "update-restart" => self.restart_into_update(),
            "computer" => self.screen = Screen::Computer(s("address")),
            "about" => self.dialog = Some(Dialog::About),
            "pair" => self.dialog = Some(Dialog::Pair { waiting: None, problem: None, address: address().unwrap_or_default() }),
            "set-relay" => crate::relay_cmds::handle_set_relay(&mut self.store, v), "set-computer-relay" => crate::relay_cmds::handle_set_computer_relay(&mut self.store, v),
            "pair-go" => {
                let (address, fp) = match crate::relay_cmds::parse_pair_go(&mut self.store, &s("address"), v.get("fingerprint").and_then(Value::as_str)) {
                    Ok(res) => res, Err(msg) => { self.dialog = Some(Dialog::Pair { waiting: None, problem: Some(msg), address: s("address") }); return true; }
                };
                if let Some(f) = fp { self.store.ensure_computer(&address, ""); self.store.update(&address, |c| c.expect_fingerprint = Some(f)); }
                let target = self.target_of(&address);
                self.dialog = Some(Dialog::Pair { waiting: Some(host_part(&address).to_owned()), problem: None, address: address.clone() });
                self.start_attempt(target, Purpose::Pair);
            }
            "second-factor-go" => {
                let code: String = v.s("code").chars().filter(|c| !c.is_whitespace()).collect();
                // Six digits, or the dialog stays as it is.
                if code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) {
                    if let Some(live) = self.live.as_ref() {
                        live.session.client.second_factor(&code, v.b("remember"));
                    }
                    self.dialog = None;
                }
            }
            "ok" => self.dialog_ok(),
            "cancel" => self.dialog_cancel(),
            "connect" => self.connect(&with_port(&s("address"))),
            "cancel-connect" => {
                self.give_up();
                self.screen = Screen::Computers;
            }
            "rename" => {
                let name = s("name");
                let name = name.trim();
                if !name.is_empty() {
                    self.store.update(&s("address"), |c| c.name = name.to_owned());
                }
            }
            "edit-address" => {
                let a = s("address");
                self.dialog = Some(Dialog::Address { address: a, problem: None });
            }
            "address-go" => {
                let Some(Dialog::Address { address: old, .. }) = self.dialog.clone() else { return true };
                let new = with_port(&s("address"));
                if host_part(&new).is_empty() {
                    return true;
                }
                match self.store.readdress(&old, &new) {
                    Ok(()) => {
                        self.reach.remove(&old);
                        self.dialog = None;
                        match &mut self.screen {
                            Screen::Computer(cur) if *cur == old => *cur = new,
                            Screen::Problem(target, _) if target.address == old => target.address = new,
                            _ => {}
                        }
                    }
                    Err(why) => self.dialog = Some(Dialog::Address { address: old, problem: Some(why) }),
                }
            }
            "forget" => self.dialog = Some(Dialog::Forget(s("address"))),
            "wake" => self.wake(&s("address")),
            "disconnect" => self.stop(None),
            "unlock" => {
                let Screen::Problem(target, _) = self.screen.clone() else { return true };
                let typed = s("password");
                if typed.is_empty() {
                    return true;
                }
                let computer = self.store.key(&target.address).unwrap_or_default();
                self.remember = v.b("remember");
                self.unlock = Some(typed.clone());
                self.unlocking = Some(Unlocking { remember: v.b("remember") && !computer.is_empty(), computer, password: typed, kept: false });
                self.connect(&target.address);
            }
            "choose" => self.choose(v.s("choice"), v.n("index") as usize, address()),
            "toggle" => match (v.s("flag"), address()) {
                ("sound", Some(a)) => {
                    let on = !self.store.find(&a).is_some_and(|c| c.media.sound);
                    self.store.update(&a, |c| c.media.sound = on);
                }
                ("clipboard", Some(a)) => {
                    let on = !self.store.find(&a).is_some_and(|c| c.media.clipboard);
                    self.store.update(&a, |c| c.media.clipboard = on);
                }
                (flag, _) => {
                    let st = &mut self.store.settings;
                    match flag {
                        "match-refresh" => st.match_refresh = !st.match_refresh,
                        "ctrl-as-command" => st.input.ctrl_as_command = !st.input.ctrl_as_command,
                        "shortcuts" => st.shortcuts = !st.shortcuts,
                        "sound" => st.media.sound = !st.media.sound,
                        "clipboard" => st.media.clipboard = !st.media.clipboard,
                        "variable-refresh" => st.variable_refresh = !st.variable_refresh,
                        "hdr" => st.hdr = !st.hdr,
                        _ => return false,
                    }
                    self.store.save_settings();
                }
            },
            "set" => {
                let st = &mut self.store.settings;
                match v.s("what") {
                    "touch" => st.input.touch = !st.input.touch,
                    "game-controllers" => st.input.gamepad = !st.input.gamepad,
                    "allow-microphone" => st.media.microphone = !st.media.microphone,
                    "allow-camera" => st.media.camera = !st.media.camera,
                    "wake" => return true,
                    _ => return false,
                }
                self.store.save_settings();
            }
            "start-fullscreen" => {
                self.store.settings.fullscreen = !self.store.settings.fullscreen;
                self.store.save_settings();
            }
            "figures" => {
                self.store.settings.figures = !self.store.settings.figures;
                self.store.save_settings();
            }
            "fullscreen" => self.want_fullscreen = Some(!self.fullscreen),
            "bar-mode" => {
                self.store.settings.hover_bar = v.b("hover");
                self.store.save_settings();
            }
            "place" => {
                let Some(p) = crate::PLACEMENTS.iter().find(|p| p.1 == v.s("placement")).map(|p| p.0) else { return false };
                let Some(a) = self.live.as_ref().filter(|l| l.placement != p).map(|l| l.target.address.clone()) else { return true };
                self.said_placement = None;
                self.store.update(&a, |c| c.placement = p);
                self.reconnect();
            }
            // The Picture menu's sizes: kept for this computer, and asked of it at the next
            // look (`follow_window`), with no new session.
            "picture-size" => {
                let Some((a, placement)) = self.live.as_ref().map(|l| (l.target.address.clone(), l.placement)) else { return true };
                let most = SIZES[(v.n("n") as usize).min(SIZES.len() - 1)].0;
                self.store.update(&a, |c| c.max_height = most);
                let updated_display = self.display_for(Some(&a), placement);
                if let Some(live) = self.live.as_mut()
                    && let Some(g) = live.gaming.as_mut()
                    && g.restore_display.is_some()
                {
                    g.restore_display = Some(updated_display);
                }
                self.say(&format!("picture size: {}", SIZES.iter().find(|s| s.0 == most).map_or("", |s| s.1)));
            }
            "gaming-mode" => self.toggle_gaming_mode(),
            // The Picture menu's tick: whether this computer may send a smaller picture while
            // its encoder can't keep up. Said to it at once.
            "adapt" => {
                let Some(live) = self.live.as_ref() else { return true };
                let a = live.target.address.clone();
                let on = !self.store.find(&a).is_none_or(|c| c.adapt);
                if live.offers("adapt") {
                    live.session.client.send_message(Message::Configure { display: None, bitrate: None, decoders: None, adapt: Some(on), gaming: None });
                }
                self.store.update(&a, |c| c.adapt = on);
                self.say(&format!("a smaller picture while the computer can't keep up: {}", if on { "allowed" } else { "not allowed" }));
            }
            "pick" => {
                let q = match v.s("quality") {
                    "sharp" => Quality::Sharp,
                    "hevc" => Quality::Hevc,
                    "av1" => Quality::Av1,
                    "auto" | "automatic" => Quality::Automatic,
                    _ => return false,
                };
                let Some(a) = self.live.as_ref().filter(|l| l.quality != q).map(|l| l.target.address.clone()) else { return true };
                self.store.update(&a, |c| c.quality = q);
                self.reconnect();
            }
            "bitrate" => {
                let step = (v.n("step") as usize).min(BITRATES.len() - 1);
                self.set_bitrate(BITRATES[step]);
            }
            "sound" => self.toggle_sound(),
            "clipboard" => self.toggle_clipboard(),
            "mic" => self.toggle_mic(),
            "camera" => self.toggle_camera(),
            "send-file" => self.send_file(),
            "pick-folder" => self.pick_folder(),
            "keys" => self.send_keys(v.s("keys")),
            "dark" => self.dark = v.b("on"),
            "walk" => {}
            _ => return false,
        }
        true
    }

    fn dialog_ok(&mut self) {
        match self.dialog.clone() {
            Some(Dialog::Paired { .. }) => {
                self.dialog = None;
                if let Some((session, target)) = self.held.take() {
                    // If the connection has gone meanwhile, the session page says so.
                    self.enter(session, &target);
                }
            }
            Some(Dialog::Forget(address)) => {
                self.dialog = None;
                if self.live.as_ref().is_some_and(|l| l.target.address == address) {
                    self.stop(None);
                }
                if let Some(computer) = self.store.key(&address) {
                    crate::keyring::forget(&computer);
                }
                self.store.forget(&address);
                self.reach.remove(&address);
                if matches!(self.screen, Screen::Computer(_) | Screen::Problem(..)) {
                    self.screen = Screen::Computers;
                }
            }
            Some(Dialog::About) => self.dialog = None,
            _ => {}
        }
    }

    fn dialog_cancel(&mut self) {
        match self.dialog.take() {
            Some(Dialog::Pair { waiting: Some(_), .. }) => self.give_up(),
            Some(Dialog::Code { .. }) => {
                self.give_up();
                if self.screen == Screen::Connecting {
                    self.screen = Screen::Computers;
                }
            }
            // Not giving the code: the session is over.
            Some(Dialog::SecondFactor { .. }) => self.stop(None),
            // The connection kept from pairing isn't wanted now.
            Some(Dialog::Paired { .. }) => {
                if let Some((session, _)) = self.held.take() {
                    drop(session);
                }
            }
            _ => {}
        }
    }

    /// Try to wake a computer, then connect to it once it has had time to come up.
    fn wake(&mut self, address: &str) {
        let cards: Vec<String> = self.store.find(address).map(|c| c.cards.split(',').filter(|c| !c.is_empty()).map(str::to_owned).collect()).unwrap_or_default();
        let name = self.name_of(address);
        if !crate::nearby::wake(&cards) {
            self.toast(&format!("{name} can't be woken from here: the waking packet couldn't be sent"));
            return;
        }
        self.toast(&format!("Waking {name}: connecting in ten seconds"));
        self.reach.remove(address);
        self.screen = Screen::Problem(self.target_of(address), ProblemShown { kind: "asleep", said: String::new() });
        self.waking = Some((address.to_owned(), Instant::now() + Duration::from_secs(10)));
    }

    fn toggle_sound(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        let on = !live.sound_on && live.offers("sound");
        match live.session.set_sound(on, self.args.sound_to.as_deref()) {
            Ok(()) => live.sound_on = on,
            Err(e) => {
                live.sound_on = false;
                self.toast(&format!("The sound can't be played here: {e:#}"));
            }
        }
    }

    fn toggle_clipboard(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        let on = !live.clipboard_on && live.offers("clipboard");
        live.clipboard_on = on;
        live.session.share_clipboard(on);
        // What is on this clipboard now goes over, as the computer's comes here.
        self.clipboard_seen = None;
        self.from_computer = None;
    }

    fn toggle_mic(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        let on = !live.mic_on && live.offers("mic");
        match live.session.set_microphone(on, self.args.mic_from.as_deref()) {
            Ok(()) => live.mic_on = on,
            Err(e) => {
                live.mic_on = false;
                self.toast(&format!("The microphone can't be used: {e:#}"));
            }
        }
    }

    fn toggle_camera(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        let on = !live.camera_on && live.offers("camera");
        live.session.set_camera(on, self.args.camera_from.as_deref());
        live.camera_on = on;
    }

    /// Send Keys: a combination the other computer's system takes for itself.
    fn send_keys(&mut self, which: &str) {
        let Some(live) = self.live.as_ref() else { return };
        // USB usages: Ctrl 0xE0, Alt 0xE2, Shift 0xE1, Super 0xE3.
        let keys: &[u16] = match which {
            "ctrl-alt-del" => &[0xE0, 0xE2, 0x4C],
            "win" => &[0xE3],
            "win-l" => &[0xE3, 0x0F],
            "alt-tab" => &[0xE2, 0x2B],
            "alt-f4" => &[0xE2, 0x3D],
            "ctrl-shift-esc" => &[0xE0, 0xE1, 0x29],
            "print" => &[0x46],
            _ => return,
        };
        crate::input::flush_pointer();
        for k in keys {
            live.session.client.send(remoteman_core::Event::Key { usage: *k, down: true });
        }
        for k in keys.iter().rev() {
            live.session.client.send(remoteman_core::Event::Key { usage: *k, down: false });
        }
    }

    /// Send a file: chosen in the desktop's file chooser, on a thread of its own.
    fn send_file(&mut self) {
        if !self.live.as_ref().is_some_and(|l| l.offers("files")) {
            return;
        }
        let tx = self.chosen.0.clone();
        let notify = self.notify.clone();
        std::thread::spawn(move || {
            let request = remoteman_ui::file_chooser::PathRequest::open_file("Send a File");
            let _ = tx.send(chosen(request));
            if let Some(n) = notify {
                n();
            }
        });
    }

    fn pick_folder(&mut self) {
        let tx = self.chosen.0.clone();
        let notify = self.notify.clone();
        self.picking_folder = true;
        std::thread::spawn(move || {
            let mut request = remoteman_ui::file_chooser::PathRequest::new(remoteman_ui::file_chooser::PathKind::Open { folders: true, multiple: false, accept: Some("Choose".into()) });
            request.title = Some("Where Files from Computers Go".into());
            let _ = tx.send(chosen(request));
            if let Some(n) = notify {
                n();
            }
        });
    }

    /// What the window's thread does every 16 ms.
    pub fn tick(&mut self, window: &mut Window, cx: &mut App) -> bool {
        // The window: its size, the monitor it is on, full screen.
        // The window's own area: without the frame's shadow on the edges that aren't against
        // something (client-side decorations).
        let size = window.viewport_size();
        let (mut w, mut h) = (f32::from(size.width), f32::from(size.height));
        if let gpui::Decorations::Client { tiling } = window.window_decorations()
            && !window.is_fullscreen()
        {
            let edge = |tiled: bool| if tiled { 0.0 } else { remoteman_ui::frame::INSET };
            w -= edge(tiling.left) + edge(tiling.right);
            h -= edge(tiling.top) + edge(tiling.bottom);
        }
        self.window_size = (w, h);
        self.fit_window(window, cx, (f32::from(size.width) - w, f32::from(size.height) - h));
        // The picture's surface: shown only in a session, timed as the settings say; what it heard.
        if let Some(p) = SCREEN.lock().unwrap().as_mut() {
            if self.screen != Screen::Session {
                p.hide();
            }
            p.set_timing(self.store.settings.timing);
            p.set_game(self.store.settings.variable_refresh || self.live.as_ref().is_some_and(|l| l.gaming.is_some()));
            if let Some(rate) = p.refresh() {
                self.monitor.refresh = rate;
            }
            self.screen_headroom = p.screen_headroom();
            self.on_screen = p.shown();
        }
        let presented = self.on_screen.presented;
        let new = presented.saturating_sub(std::mem::replace(&mut self.presented, presented));
        self.pictures_shown(new);
        self.maybe_report_vsync_phase();
        if let Some(display) = window.display(cx) {
            let b = display.bounds();
            let scale = window.scale_factor();
            self.monitor.width = (f32::from(b.size.width) * scale).round() as u32;
            self.monitor.height = (f32::from(b.size.height) * scale).round() as u32;
            self.monitor.scale = scale;
            // The size as the picture's surface heard it, where it heard it (see `monitor_size`).
            let at = (f32::from(b.origin.x).round() as i32, f32::from(b.origin.y).round() as i32);
            if let Some((w, h)) = SCREEN.lock().unwrap().as_mut().and_then(|p| p.monitor_size(at)) {
                (self.monitor.width, self.monitor.height) = (w, h);
            }
        }
        let full = window.is_fullscreen();
        if full != self.fullscreen {
            self.fullscreen = full;
            self.changed = true;
        }
        if let Some(want) = self.want_fullscreen.take()
            && want != full
        {
            window.toggle_fullscreen();
        }
        if let Some(address) = self.first.take() {
            self.connect(&address);
        }
        // Input: nothing goes to a computer outside its session (or while view-only); settings
        // changed in the window apply at once; F11 is full screen.
        {
            let mut input = STATE_INPUT.lock().unwrap();
            let session = self.screen == Screen::Session && self.dialog.is_none() && self.live.as_ref().is_some_and(|l| l.offers("input"));
            if !session && input.forwarding {
                input.forwarding = false;
                drop(input);
                crate::input::wake();
            } else if let Some(t) = input.target.as_mut()
                && (t.input != self.store.settings.input || t.shortcuts != self.store.settings.shortcuts)
            {
                t.input = self.store.settings.input;
                t.shortcuts = self.store.settings.shortcuts;
                drop(input);
                crate::input::wake();
            }
        }
        if crate::input::FULLSCREEN_ASKED.swap(false, Ordering::Relaxed) {
            self.want_fullscreen = Some(!self.fullscreen);
        }
        if let Some(live) = self.live.as_ref() {
            crate::input::set_rtt_us(effective_rtt_us(&live.session.client));
        }
        crate::input::poll_coalescer();
        // Game controllers: the computer's while it lists `gamepad`, the setting is on, and its
        // session has the keyboard with nothing of the app's own in front (docs/PROTOCOL.md,
        // "Game controllers"). They are read from the first time that is so.
        let forwarding = self.screen == Screen::Session && self.dialog.is_none() && window.is_window_active() && STATE_INPUT.lock().unwrap().forwarding;
        let pads_to = self.live.as_ref().filter(|l| forwarding && FEATURES.gamepad && self.store.settings.input.gamepad && l.offers("gamepad")).map(|l| l.session.client.clone());
        if pads_to.is_some() && self.pads.is_none() {
            let send = |client: &Client, event| {
                if std::env::var_os("REMOTEMAN_DEBUG").is_some() {
                    eprintln!("input: {event:?}");
                }
                client.send(event);
            };
            self.pads = Some(Arc::new(Pads::start(send, |line| eprintln!("remoteman: {line}"))));
        }
        if let Some(pads) = &self.pads {
            if let Some(live) = &self.live {
                let mut sink = live.session.shared.rumble_sink.lock().unwrap();
                if sink.is_none() {
                    let weak = Arc::downgrade(pads);
                    *sink = Some(Arc::new(move |pad, large, small| {
                        if let Some(pads) = weak.upgrade() {
                            pads.rumble(pad, large, small);
                        }
                    }));
                }
            }
            pads.update(pads_to.as_ref());
        }
        // Answers to attempts.
        while let Ok((id, result)) = self.results.1.try_recv() {
            self.answered(id, result);
        }
        // A code to compare, while the computer's owner is asked.
        if FEATURES.pairing_code
            && self.attempt.is_some()
            && !matches!(self.dialog, Some(Dialog::Code { .. }))
            && let Some((code, seconds)) = self.pairing.lock().unwrap().clone()
        {
            let name = self.attempt.as_ref().map(|a| a.target.name.clone()).unwrap_or_default();
            self.dialog = Some(Dialog::Code { name, code, until: Instant::now() + Duration::from_secs(seconds as u64) });
            self.changed = true;
        }
        if matches!(self.dialog, Some(Dialog::Code { .. })) && self.last_second.elapsed() >= Duration::from_secs(1) {
            self.changed = true;
        }
        // Files chosen, and a folder.
        while let Ok(chosen) = self.chosen.1.try_recv() {
            let path = match chosen {
                Ok(Some(path)) => path,
                Ok(None) => {
                    self.picking_folder = false;
                    continue;
                }
                Err(why) => {
                    self.picking_folder = false;
                    self.toast(&why);
                    continue;
                }
            };
            if std::mem::take(&mut self.picking_folder) {
                self.store.settings.folder = path.display().to_string();
                self.store.save_settings();
                self.changed = true;
                continue;
            }
            let sent = self.live.as_ref().map(|l| l.session.send_file(&path));
            match sent {
                Some(Ok(name)) => self.toast(&format!("Sending {name}…")),
                Some(Err(e)) => self.toast(&format!("{} can't be sent: {e}", path.display())),
                None => {}
            }
        }
        // Another try, when one is due.
        if self.retry_at.is_some_and(|t| Instant::now() >= t)
            && let Screen::Problem(target, _) = self.screen.clone()
        {
            self.retry_at = None;
            self.connect(&target.address);
        }
        if let Some((address, at)) = self.waking.clone()
            && Instant::now() >= at
        {
            self.waking = None;
            if self.live.is_none() && matches!(&self.screen, Screen::Problem(t, _) if t.address == address) {
                self.connect(&address);
            }
        }
        // The session.
        if let Some(live) = self.live.as_ref() {
            let s = &live.session.shared;
            if let Some(left) = s.second_factor.lock().unwrap().take() {
                self.dialog = Some(Dialog::SecondFactor { name: live.target.name.clone(), left });
                self.changed = true;
            }
            if s.stuck.swap(false, Ordering::Relaxed) {
                self.say("the decoder took frames and gave no picture: asking the computer for a keyframe");
                live.session.client.send_message(Message::Keyframe);
            }
            let closed = s.closed.lock().unwrap().clone();
            if let Some(reason) = closed {
                self.stop(Some(&format!("The connection ended: {reason}")));
            }
        }
        self.arrivals(cx);
        if self.toast.as_ref().is_some_and(|t| t.1.elapsed() >= TOAST_FOR) {
            self.toast = None;
            self.changed = true;
        }
        if self.last_second.elapsed() >= Duration::from_secs(1) {
            self.last_second = Instant::now();
            self.clipboard(cx);
            self.remember_cards();
            self.second();
        }
        self.quit_after();
        std::mem::take(&mut self.changed)
    }
}

/// What the desktop's file chooser gave: the first thing chosen, if anything was.
fn chosen(request: remoteman_ui::file_chooser::PathRequest) -> Result<Option<PathBuf>, String> {
    match futures::executor::block_on(remoteman_ui::file_chooser::ask(None, request)) {
        remoteman_ui::file_chooser::Answer::Chosen(v) => Ok(v.into_iter().next()),
        remoteman_ui::file_chooser::Answer::Failed(why) => Err(why),
    }
}

/// `host` without the usual port, as the list shows it.
fn short(address: &str) -> String {
    address.strip_suffix(":7791").unwrap_or(address).to_owned()
}

fn reach_word(r: Option<Reach>) -> &'static str {
    match r {
        Some(Reach::Online) => "online",
        Some(Reach::Asleep) => "asleep",
        Some(Reach::Unreachable) => "unreachable",
        None => "",
    }
}

/// A mark of a copy, to tell it from the next one.
fn mark_of(kind: &str, bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (kind, bytes).hash(&mut h);
    h.finish()
}

/// The engine as the window's platform.
pub struct Linux {
    pub engine: Engine,
    pub last_saved_bounds: Option<SavedWindowBounds>,
    pub pending_bounds: Option<(SavedWindowBounds, Instant)>,
}

impl Linux {
    pub fn new(engine: Engine) -> Self {
        let last_saved_bounds = SavedWindowBounds::load(&engine.args.state);
        Self { engine, last_saved_bounds, pending_bounds: None }
    }
}

impl Platform for Linux {
    fn start(&mut self, notify: Notify) -> Result<(), String> {
        let notify = Arc::new(notify);
        self.engine.notify = Some(notify.clone());
        // Opened from an AppImage: it updates itself (or says why it can't).
        if std::env::var_os("APPIMAGE").is_some() {
            let n = notify.clone();
            self.engine.updater = Some(Updater::start(LINUX_VIEWER, &self.engine.args.state, move || n()));
        }
        if FEATURES.discovery {
            let n = notify.clone();
            crate::nearby::watch(self.engine.nearby.clone(), move || n());
        }
        let e = &mut self.engine;
        match e.args.host.clone() {
            // A computer on the command line: connected to as soon as the window is up.
            Some(host) => {
                e.screen = Screen::Connecting;
                e.first = Some(with_port(&host));
            }
            None if e.args.pair => e.dialog = Some(Dialog::Pair { waiting: None, problem: None, address: String::new() }),
            None => {}
        }
        Ok(())
    }

    fn state(&mut self) -> Option<Value> {
        Some(self.engine.state())
    }

    fn command(&mut self, v: &Value) -> bool {
        let taken = self.engine.command(v);
        self.engine.wake_window();
        taken
    }

    fn say(&self, line: &str) {
        self.engine.say(line);
    }

    fn bounds(&self, cx: &App) -> Option<(Option<DisplayId>, WindowBounds)> {
        SavedWindowBounds::load(&self.engine.args.state).and_then(|b| b.resolve(cx, (720.0, 520.0)))
    }

    fn shown(&mut self, window: &mut Window) -> Result<(), String> {
        // The picture's own surface, under the window's (Wayland only).
        let presenter = Presenter::new(window);
        self.engine.say(if presenter.is_some() { "the picture has a surface of its own" } else { "no picture surface: not on Wayland, or the compositor lacks subsurfaces or viewporter" });
        *SCREEN.lock().unwrap() = presenter;
        crate::input::start(window);
        Ok(())
    }

    fn close(&mut self, window: &Window, cx: &App) -> i32 {
        if let Some(bounds) = SavedWindowBounds::from_window(window, cx)
            && self.last_saved_bounds.as_ref() != Some(&bounds)
        {
            bounds.save(&self.engine.args.state);
            self.last_saved_bounds = Some(bounds);
            self.pending_bounds = None;
        }
        self.engine.stop(None);
        SCREEN.lock().unwrap().take();
        0
    }

    fn effect(&mut self, e: &Value, window: &mut Window) -> bool {
        match e.s("do") {
            "fullscreen" => window.toggle_fullscreen(),
            _ => return false,
        }
        true
    }

    fn tick(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if !window.is_fullscreen()
            && let Some(bounds) = SavedWindowBounds::from_window(window, cx)
        {
            if self.last_saved_bounds.as_ref() != Some(&bounds) {
                let now = Instant::now();
                match &self.pending_bounds {
                    Some((pending, since)) if *pending == bounds => {
                        if now.duration_since(*since) >= Duration::from_millis(500) {
                            bounds.save(&self.engine.args.state);
                            self.last_saved_bounds = Some(bounds);
                            self.pending_bounds = None;
                        }
                    }
                    _ => {
                        self.pending_bounds = Some((bounds, now));
                    }
                }
            } else {
                self.pending_bounds = None;
            }
        }
        self.engine.tick(window, cx)
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Current host session clock in microseconds via `remoteman_core::ffi::rm_client_input_clock`
/// (returns `None` before clock sync completes or if pings have expired).
fn client_host_clock_us(client: &Client) -> Option<u64> {
    let mut rtt_us = 0u64;
    // SAFETY: `client` is a valid shared reference to a live `Client`, and `rtt_us` is a valid
    // stack-allocated out-parameter.
    let host_us = unsafe { remoteman_core::ffi::rm_client_input_clock(client as *const Client, &mut rtt_us) };
    (host_us > 0).then_some(host_us)
}

/// Words as a sentence: a capital first, a full stop last.
fn sentence(words: &str) -> String {
    let mut chars = words.trim().chars();
    let mut out: String = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    out.push_str(chars.as_str());
    if !out.is_empty() && !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}
