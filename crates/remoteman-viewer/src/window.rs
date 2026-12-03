//! The window and what moves it from one screen to the next: the list of computers, an attempt
//! to connect, the session, and back.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::Ordering;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use remoteman_core::{Chroma, Codec, Display, Event, Mode, Placement};

use crate::features::FEATURES;
use crate::store::{Quality, Store};
use crate::stream::{Request, Session};
use crate::video::Video;
use crate::{Args, computers, pair, prefs, session, shot, status};

/// A computer to connect to.
#[derive(Clone)]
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

pub struct App {
    pub args: Args,
    pub app: adw::Application,
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    /// The pages before a session (`front`) and the session itself (`stream`).
    stack: gtk::Stack,
    pub nav: adw::NavigationView,
    pub store: RefCell<Store>,
    pub list: computers::List,
    pub view: session::View,
    /// The picture itself.
    pub video: Rc<Video>,
    pub session: RefCell<Option<Session>>,
    /// The clipboard is shared with the computer of the session (while it allows that).
    pub clipboard_on: Cell<bool>,
    /// A mark of what was last put on this clipboard from the computer, so that it isn't sent
    /// straight back.
    from_computer: Cell<Option<u64>>,
    /// Who the session, or the attempt under way, is with.
    pub target: RefCell<Option<Target>>,
    /// Counts attempts to connect, so that an answer to one that was given up is recognised.
    attempt: Cell<u32>,
    /// Hide the window's bar while connected.
    pub hover_bar: Cell<bool>,
    /// Seconds of streaming counted, for the line in the log every ten.
    pub log_tick: Cell<u32>,
    /// When this run's first session was first seen by `tick` (for the test above).
    pub tick_started: Cell<Option<std::time::Instant>>,
    /// For the same line: pictures shown and input events sent since the last one.
    pub shown_window: Cell<u32>,
    /// For finding stalls (see the log line): microseconds, the longest since last written.
    pub last_tick: Cell<Option<std::time::Instant>>,
    pub tick_gap_max: Cell<u32>,
    pub wait_max: Cell<u32>,
    /// Pictures shown and not yet known to have reached the screen: the frame clock's counter
    /// of the frame that drew each, and when its frame arrived (GLib's monotonic clock, µs).
    to_screen_pending: RefCell<std::collections::VecDeque<(i64, i64)>>,
    /// From a frame's arrival to the screen showing its picture, in ms, since last logged; and
    /// pictures whose frame GTK gave no presentation time for.
    to_screen: RefCell<Vec<f64>>,
    unpresented: Cell<u32>,
    pub loop_gap_max: Cell<u32>,
    pub second_max: Cell<u32>,
    pub drawn_window: Cell<u32>,
    pub inputs: Cell<u32>,
    /// With "The window's size": the display last asked of the computer, and the size the
    /// picture's place had at the last look.
    pub asked: Cell<Option<(u32, u32)>>,
    pub wanted: Cell<(u32, u32)>,
    /// The pointer is at the top edge (or on the bar), so a hidden bar is out.
    pub bar_out: Cell<bool>,
    /// The placement from the command line, until another is chosen in the window.
    pub said_placement: Cell<Option<Placement>>,
    /// What is known of each computer, by address. Today that is only that it didn't answer
    /// when it was last tried in this run; online and asleep wait for `Features::presence`.
    pub reach: RefCell<HashMap<String, status::Reach>>,
    /// How the last attempt or session ended, for `--quit-after`.
    ended: RefCell<String>,
    /// Keys the other computer has been told are down.
    pub held: RefCell<HashSet<u16>>,
    /// System shortcuts were given back to this computer with Ctrl+Alt, until it is pressed again.
    pub released: Cell<bool>,
    /// Ctrl and Alt on their way to being pressed and let go alone: which of them have been
    /// down, and whether another key spoiled it.
    pub chord: Cell<(bool, bool, bool)>,
    /// The pointer held in the window, its raw movement sent, while that is wanted.
    /// Every advertisement of a remoteman host seen on this network now.
    pub nearby: RefCell<Vec<crate::nearby::Found>>,
    /// The code to compare while a computer's owner is asked about this device, and the
    /// seconds they have (set by the attempt that is running).
    pub pairing: std::sync::Arc<std::sync::Mutex<Option<(String, u32)>>>,
    /// The password typed for a locked computer, for the next try and no longer.
    pub unlock: RefCell<Option<String>>,
    /// The password on its way to a locked computer: for which computer (its key), whether it
    /// is to be remembered if it works, and whether it came from the keyring.
    pub unlocking: RefCell<Option<Unlocking>>,
    /// How many tries in a row a computer has answered that it is logging in.
    pub logging_in: Cell<u32>,
    /// The second display's window, while there is one, and which display the pointer is on.
    pub second: RefCell<Option<crate::second::Second>>,
    pub pointer_on: Cell<u8>,
    pub capture: RefCell<Option<crate::capture::Capture>>,
    /// How far a captured pointer has been sent in this run, for tests.
    pub moved: Cell<(f64, f64)>,
    /// The other computer's cursor as it last said: its image, the image's size and the spot
    /// in it that points (in the other display's pixels); and where it last said it was.
    pub remote_pointer: RefCell<Option<(gdk::Texture, (u32, u32), (i32, i32))>>,
    pub remote_at: Cell<Option<(f32, f32, bool)>>,
    /// The fingers on a touchscreen that the other computer knows of: each one's place in
    /// this list is its number there.
    pub fingers: RefCell<Vec<Option<usize>>>,
    /// The window's size before a session made it larger.
    front_size: Cell<Option<(i32, i32)>>,
    /// Go back to full screen when the next session starts (it was left to reconnect).
    refull: Cell<bool>,
    /// The count of pictures shown when the session started, to tell whether it showed any.
    shown_before: Cell<u32>,
    /// This session has said that the computer sends no 4:4:4.
    said_no_444: Cell<bool>,
}

const STYLE: &str = "
.rm-video { background: black; }
.rm-waiting { color: white; }
/* The session's bar: a pill floating over the picture, with a background of its own that
   reads on any picture, a hairline edge and a soft shadow. */
/* Its colours are its own, not the theme's: a theme may make bars and menus see-through
   (for the compositor to blur what is behind them), and over a moving picture nothing blurs
   it, so the bar and its menus would be unreadable. Adwaita's own, nearly opaque. */
.rm-pill { padding: 5px 6px; border-radius: 999px; background-color: rgba(255, 255, 255, 0.96); color: rgba(0, 0, 0, 0.8); border: 1px solid rgba(0, 0, 0, 0.13); box-shadow: 0 1px 2px alpha(black, 0.2), 0 6px 20px alpha(black, 0.3); }
popover.rm-over-picture > contents, popover.rm-over-picture > arrow { background-color: rgb(255, 255, 255); color: rgba(0, 0, 0, 0.8); }
.rm-dark .rm-pill { background-color: rgba(48, 48, 48, 0.96); color: rgb(255, 255, 255); border-color: rgba(255, 255, 255, 0.13); }
.rm-dark popover.rm-over-picture > contents, .rm-dark popover.rm-over-picture > arrow { background-color: rgb(56, 56, 61); color: rgb(255, 255, 255); }
.rm-pill button { border-radius: 999px; }
.rm-pill .rm-disconnect { padding-left: 14px; padding-right: 14px; font-weight: 700; }
.rm-pill .rm-pill-sep { margin: 8px 4px; background-color: alpha(currentColor, 0.15); }
.rm-state { font-size: 13px; font-weight: 700; }
.rm-dot { min-width: 8px; min-height: 8px; border-radius: 4px; background-color: currentColor; }
.rm-code { font-size: 52px; font-weight: 800; letter-spacing: 2px; font-feature-settings: 'tnum'; }
.rm-figures { padding: 10px 14px; border-radius: 12px; }
.rm-figures .rm-key { font-size: 11px; font-weight: 700; letter-spacing: 0.2px; color: #c9c9cf; }
.rm-figures .rm-value { font-size: 15px; font-weight: 700; font-feature-settings: 'tnum'; }
.rm-menu { padding: 0; }
.rm-icon > button { padding-left: 9px; padding-right: 9px; }
.rm-menu .rm-item { min-height: 32px; padding: 0 9px; border-radius: 6px; font-weight: 400; }
.rm-menu .rm-section { font-size: 13px; font-weight: 700; padding: 6px 9px 4px; }
.rm-menu .rm-hint { font-size: 13px; }
.rm-menu separator { margin: 6px 0; }
.rm-mono .subtitle { font-family: monospace; }
.rm-hint-below { font-size: 13px; }
.rm-keycap { min-width: 14px; min-height: 26px; padding: 0 7px; border-radius: 6px; font-size: 13px; font-weight: 700; background-color: alpha(currentColor, 0.08); box-shadow: inset 0 -2px alpha(currentColor, 0.13); }
";

/// A stream as the menus name it: `AV1, 10-bit`, `HEVC 4:4:4, 10-bit`.
fn mode_name(mode: &Mode) -> String {
    let codec = match mode.codec {
        Codec::Av1 => "AV1",
        Codec::Hevc => "HEVC",
    };
    let chroma = if mode.chroma == Chroma::C444 { " 4:4:4" } else { "" };
    format!("{codec}{chroma}, {}-bit", mode.depth)
}

impl App {
    pub fn streaming(&self) -> bool {
        self.session.borrow().is_some()
    }

    pub fn send(&self, event: Event) {
        self.inputs.set(self.inputs.get() + 1);
        if let Some(s) = self.session.borrow().as_ref() {
            s.client.send(event);
        }
    }

    /// Keys typed in the window go to the other computer: there is a session, and nothing of
    /// this app's own (a dialog, a menu) is open in front of it.
    pub fn forwarding(&self) -> bool {
        self.streaming() && self.window.visible_dialog().is_none() && !self.view.menu_open()
    }

    /// Show or hide the session's pill. While a stream is up it is hidden in full screen, and
    /// in a window too if the user chose that; the pointer at the top edge brings it out. It
    /// floats over the picture, which has the whole window either way.
    pub fn place_bar(&self) {
        let hidden = self.streaming() && (self.window.is_fullscreen() || self.hover_bar.get());
        self.view.pill.set_reveal_child(!hidden || self.bar_out.get() || self.view.menu_open());
        self.view.place_figures();
        // The window no narrower than the pill, as it was no narrower than a header bar: an
        // overlay asks only for what its picture needs.
        let least = self.view.pill_box.measure(gtk::Orientation::Horizontal, -1).0;
        self.view.page.set_size_request(least + 2 * crate::session::PILL_TOP, -1);
    }

    pub fn toggle_fullscreen(&self) {
        if self.window.is_fullscreen() { self.window.unfullscreen() } else { self.window.fullscreen() }
    }

    pub fn toast(&self, text: &str) {
        // Plain text: a computer's name may hold anything.
        self.toasts.add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    /// The display to ask the host for: this monitor's, unless the command line says otherwise.
    pub fn display(&self, placement: Placement) -> Display {
        let address = self.target.borrow().as_ref().map(|t| t.address.clone());
        self.display_for(address.as_deref(), placement)
    }

    /// How many pixels the picture has to itself in the window, at this scale: all of it, as
    /// the pill floats over the picture.
    fn picture_pixels(&self, scale: f32) -> (u32, u32) {
        let (mut w, mut h) = (self.window.width(), self.window.height());
        if self.streaming() && self.video.stack.width() > 0 {
            // Connected: the picture's place as it is laid out.
            (w, h) = (self.video.stack.width(), self.video.stack.height());
        } else {
            // Not connected yet: the size the window is about to have (a small one is made
            // room in when the picture comes, see `started`).
            if !self.window.is_maximized() && !self.window.is_fullscreen() && (w < 1280 || h < 800) && w > 0 {
                (w, h) = (1280, 800);
            }
        }
        let pixels = |points: i32| (((points.max(1) as f32 * scale).round() as u32) & !1).clamp(320, 8192);
        (pixels(w), pixels(h))
    }

    /// While connected with "The window's size": when the window has changed size and has
    /// been still for a second, the computer is asked for a display of the new size. Asked
    /// once a second. Compared with what was last asked for, never with what came: a host
    /// may answer with another size (rounded, or the nearest it can do), and that must not
    /// be asked for again and again.
    fn follow_window(&self) {
        let session = self.session.borrow();
        let (Some(s), Some(target)) = (session.as_ref(), self.target.borrow().clone()) else { return };
        let most = self.store.borrow().find(&target.address).map_or(0, |c| c.max_height);
        let placement = self.choices(&target.address).0;
        // Not with a second display on: a display made afresh takes the second away.
        if most != crate::store::WINDOW || self.args.size.is_some() || placement == Placement::Mirror || !s.offers("configure") || self.second.borrow().is_some() {
            return;
        }
        let display = self.display_for(Some(&target.address), placement);
        let now = (display.width, display.height);
        let Some(asked) = self.asked.get() else { return self.asked.set(Some(now)) };
        // Still for a second: the same on two looks running.
        if now != asked && self.wanted.replace(now) == now {
            self.asked.set(Some(now));
            if self.args.ui.is_some() {
                println!("~ asked for a display of {} x {}", now.0, now.1);
            }
            s.client.send_message(remoteman_core::Message::Configure { display: Some(display), bitrate: None, decoders: None });
        }
    }

    /// The same, as it is asked of the computer at this address (its picture size may have
    /// been chosen smaller).
    pub fn display_for(&self, address: Option<&str>, placement: Placement) -> Display {
        let monitor = self
            .window
            .surface()
            .and_then(|s| gdk::Display::default().and_then(|d| d.monitor_at_surface(&s)))
            .or_else(|| gdk::Display::default().and_then(|d| d.monitors().item(0)).and_downcast::<gdk::Monitor>());
        let (mut w, mut h, mut scale, mut refresh) = (1920u32, 1080u32, 1.0f32, 60u32);
        if let Some(m) = monitor {
            let g = m.geometry();
            scale = m.scale() as f32;
            w = (g.width() as f64 * m.scale()).round() as u32;
            h = (g.height() as f64 * m.scale()).round() as u32;
            // Up to 240, what the hosts send at most (it was 120, what decoding and uploading
            // had been sized for). A picture the window can't take in time is replaced by the
            // newer one, never queued, so a decoder that can't keep up shows fewer, not later.
            // Without the match, 60: what every display and every stream can do.
            refresh = if self.store.borrow().settings.match_refresh { ((m.refresh_rate() as f64 / 1000.0).round() as u32).clamp(30, 240) } else { 60 };
        }
        if let Some((sw, sh)) = self.args.size {
            (w, h) = (sw, sh);
        }
        // Fewer pixels, if that was chosen for this computer.
        let most = address.and_then(|a| self.store.borrow().find(a).map(|c| c.max_height)).unwrap_or(0);
        let (mut w, mut h, scale) = crate::store::fit_lines(w, h, self.args.scale.unwrap_or(scale), most);
        // The window's own pixels, if that was chosen (a mirrored display is the computer's).
        if most == crate::store::WINDOW && self.args.size.is_none() && placement != Placement::Mirror {
            (w, h) = self.picture_pixels(scale);
        }
        Display { width: w & !1, height: h & !1, scale, refresh: self.args.refresh.unwrap_or(refresh), placement, hdr: false, headroom: 0.0 }
    }

    /// How this display is to sit among a computer's own, and which stream to ask it for.
    pub fn choices(&self, address: &str) -> (Placement, Quality) {
        let store = self.store.borrow();
        let (placement, quality) = match store.find(address) {
            Some(c) => (c.placement, c.quality),
            // Not in the list: a computer named on the command line gets the placement last
            // used, as it always has; one being paired starts as an extra display.
            None => (if self.args.host.is_some() { store.settings.placement } else { Placement::Extend }, store.settings.quality),
        };
        (self.said_placement.get().unwrap_or(placement), quality)
    }

    /// The decoders to offer for a quality, most wanted first.
    pub fn decoders(&self, quality: Quality) -> Vec<Mode> {
        quality.order(&self.args.decoders)
    }

    /// What is known of a computer before trying it, as far as this build may say.
    pub fn reach_of(&self, address: &str) -> Option<status::Reach> {
        // Seen on this network now beats what an earlier attempt found.
        if FEATURES.presence && self.seen(address).is_some() {
            return Some(status::Reach::Online);
        }
        self.reach.borrow().get(address).copied().filter(|r| FEATURES.presence || *r == status::Reach::Unreachable)
    }

    /// The name a computer goes by here.
    pub fn name_of(&self, address: &str) -> String {
        self.store.borrow().find(address).map_or_else(|| crate::store::host_part(address).to_owned(), |c| c.name.clone())
    }

    pub fn target_of(&self, address: &str) -> Target {
        Target { address: address.to_owned(), name: self.name_of(address) }
    }

    /// Show a page over the list, in place of whatever was over it.
    pub fn show_page(&self, page: &adw::NavigationPage) {
        self.nav.replace(&[self.list.page.clone(), page.clone()]);
    }

    pub fn show_list(&self) {
        self.nav.replace(&[self.list.page.clone()]);
    }

    /// Try to connect, off the main thread. `done` gets the session or what went wrong, unless
    /// the attempt was given up meanwhile (`give_up`). Returns the attempt's number.
    pub fn attempt(self: &Rc<Self>, target: &Target, pair: bool, done: impl FnOnce(&Rc<Self>, Result<Session, String>) + 'static) -> u32 {
        let id = self.attempt.get().wrapping_add(1);
        self.attempt.set(id);
        let (placement, quality) = self.choices(&target.address);
        let display = self.display_for(Some(&target.address), placement);
        self.asked.set(Some((display.width, display.height)));
        let request = Request { host: target.address.clone(), state: self.args.state.clone(), pair, display, decoders: self.decoders(quality), cursor: self.store.borrow().settings.input.draw_pointer, unlock: self.unlock.borrow_mut().take(), attach_only: self.store.borrow().find(&target.address).is_some_and(|c| c.attach_only), folder: self.store.borrow().receive_folder(), pairing: { *self.pairing.lock().unwrap() = None; self.pairing.clone() } };
        let app = self.clone();
        glib::spawn_future_local(async move {
            let result = match gio::spawn_blocking(move || Session::start(request)).await {
                Ok(Ok(session)) => Ok(session),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(_) => Err("the connection attempt crashed".to_owned()),
            };
            if app.attempt.get() != id {
                // Nobody is waiting for this one any more.
                if let Ok(session) = result {
                    session.client.close();
                }
                return;
            }
            done(&app, result);
        });
        id
    }

    /// Stop waiting for attempt `id`, if it is the one under way.
    pub fn give_up(&self, id: u32) {
        if self.attempt.get() == id {
            self.attempt.set(id.wrapping_add(1));
        }
    }

    /// Connect to a computer: the connecting page, then its session or what went wrong.
    pub fn connect(self: &Rc<Self>, target: Target, pair: bool) {
        if self.streaming() {
            return;
        }
        let (placement, _) = self.choices(&target.address);
        let to = target.clone();
        let id = self.attempt(&target, pair, move |app, result| match result {
            Ok(session) => app.enter(session, &to),
            Err(e) => app.failed(&to, &e),
        });
        let page = status::connecting(self, &target, self.display_for(Some(&target.address), placement), id);
        self.show_page(&page);
        *self.target.borrow_mut() = Some(target);
    }

    /// An attempt to connect came to nothing.
    fn failed(self: &Rc<Self>, target: &Target, error: &str) {
        *self.ended.borrow_mut() = error.to_owned();
        if self.refull.replace(false) {
            self.window.unfullscreen();
        }
        let problem = status::classify(error);
        if matches!(problem, status::Problem::Unreachable(_)) {
            self.reach.borrow_mut().insert(target.address.clone(), status::Reach::Unreachable);
        }
        computers::refresh(self);
        self.show_page(&status::problem(self, target, problem));
    }

    /// A session has started: show it.
    pub fn enter(self: &Rc<Self>, session: Session, target: &Target) {
        let (placement, quality) = self.choices(&target.address);
        {
            let mut store = self.store.borrow_mut();
            store.used(&target.address, &session.client.host_name, &session.client.host_os);
            store.update(&target.address, |c| (c.placement, c.quality) = (placement, quality));
            store.settings.placement = placement;
            store.save_settings();
        }
        let _ = std::fs::write(self.args.state.join("last-host"), &target.address);
        self.reach.borrow_mut().remove(&target.address);
        let name = self.name_of(&target.address);
        self.window.set_title(Some(&format!("{name} — remoteman")));
        let can_place = session.client.host_features.iter().any(|f| f == "placement");
        // What each choice of quality asks the computer for first.
        let first = |q: Quality| self.decoders(q).first().map(mode_name).unwrap_or_default();
        let sharp = if self.decoders(Quality::Sharp).first().is_some_and(|m| m.chroma == Chroma::C444) { first(Quality::Sharp) } else { String::new() };
        self.view.begin(&name, can_place, session.offers("mirror"), placement, quality, (first(Quality::Automatic), sharp));
        self.view.show_figures(self.store.borrow().settings.figures);
        self.video.attach(session.shared.clone());
        self.shown_before.set(self.video.shown_total.get());
        self.said_no_444.set(false);
        // What this computer's sessions start with, as its settings say (the switches in the
        // bar are then this session's own).
        let (media, input) = {
            let store = self.store.borrow();
            (store.find(&target.address).map_or(store.settings.media, |c| c.media), store.settings.input)
        };
        if self.store.borrow().settings.media.clipboard {
            self.clipboard_on.set(true);
        }
        // The computer draws its pointer into the picture: this window's own is in the way.
        if !input.draw_pointer || input.capture {
            // (Captured, the other computer's pointer is drawn over the picture where it is.)
            self.video.stack.set_cursor(gdk::Cursor::from_name("none", None).as_ref());
        }
        self.released.set(false);
        self.pointer_on.set(0);
        self.view.offer_second(session.offers("displays"));
        // The bitrate ceiling chosen for this computer, if one was.
        let most = self.store.borrow().find(&target.address).map_or(0, |c| c.bitrate);
        if most > 0 && session.offers("configure") {
            session.client.send_message(remoteman_core::Message::Configure { display: None, bitrate: Some(most * 1_000_000), decoders: None });
        }
        self.fingers.borrow_mut().clear();
        self.view.show_pointer(input.capture);
        if input.capture {
            self.hold_pointer(true);
            self.toast("The pointer is captured. Ctrl+Alt lets it go");
        }
        // So does a shared clipboard.
        let shares = session.offers("clipboard") && self.clipboard_on.get();
        self.view.offer_sharing(session.offers("clipboard"), session.offers("files"), shares);
        if shares {
            session.share_clipboard(true);
        }
        // Sound that was on carries over when the same computer is joined again.
        self.view.offer_sound(session.offers("sound"));
        if (self.args.sound || media.sound) && session.offers("sound") {
            self.view.sound.set_active(true);
        }
        if self.view.sound.is_active() {
            if let Err(e) = session.set_sound(true, self.args.sound_to.as_deref()) {
                self.toast(&format!("The sound can't be played here: {e:#}"));
            }
        }
        // And the microphone.
        self.view.offer_microphone(session.offers("mic"));
        if (self.args.mic || media.microphone) && session.offers("mic") {
            self.view.microphone.set_active(true);
        }
        if self.view.microphone.is_active() {
            if let Err(e) = session.set_microphone(true, self.args.mic_from.as_deref()) {
                self.toast(&format!("The microphone can't be used: {e:#}"));
            }
        }
        // And the camera.
        self.view.offer_camera(session.offers("camera"));
        if (self.args.camera || media.camera) && session.offers("camera") {
            self.view.camera.set_active(true);
        }
        if self.view.camera.is_active() {
            session.set_camera(true, self.args.camera_from.as_deref());
        }
        *self.session.borrow_mut() = Some(session);
        *self.target.borrow_mut() = Some(Target { address: target.address.clone(), name });
        self.ended.borrow_mut().clear();
        // Room for the picture, if the list's window was small.
        if !self.window.is_maximized() && !self.window.is_fullscreen() && (self.window.width() < 1280 || self.window.height() < 800) && self.window.width() > 0 {
            self.front_size.set(Some((self.window.width(), self.window.height())));
            self.window.set_default_size(1280, 800);
        }
        // Until the first picture comes (a computer that has to unlock or make a display takes
        // seconds), the window says so over the black.
        self.view.await_picture(Some(&self.target.borrow().as_ref().map(|t| t.name.clone()).unwrap_or_default()));
        self.stack.set_visible_child_name("stream");
        self.show_list();
        computers::refresh(self);
        self.place_bar();
        self.video.picture.grab_focus();
        self.grab_shortcuts();
        if self.refull.replace(false) || self.store.borrow().settings.fullscreen {
            self.window.fullscreen();
        }
    }

    /// The usage to send for a key on this keyboard: the settings may have one key stand in
    /// for another, and swap Ctrl and Command for a Mac.
    pub fn key_for(&self, usage: u16) -> u16 {
        let os = self.session.borrow().as_ref().map(|s| s.client.host_os.clone()).unwrap_or_default();
        self.store.borrow().settings.input.map(usage, &os)
    }

    /// Something other than Ctrl and Alt happened while they were held (a button, the wheel):
    /// it is a shortcut of the other computer's, not the chord that releases. (Movement
    /// doesn't count: a hand resting on the mouse would make the pointer impossible to free.)
    pub fn spoil_chord(&self) {
        let (ctrl, alt, _) = self.chord.get();
        if ctrl || alt {
            self.chord.set((ctrl, alt, true));
        }
    }

    /// Hold the pointer in the window and send its raw movement, or let it go.
    pub fn hold_pointer(&self, hold: bool) {
        if !hold {
            if self.capture.borrow_mut().take().is_some() {
                // This pointer is its owner's again: the one drawn over the picture goes, and
                // this one wears the other computer's cursor as it does when not captured.
                self.view.draw_pointer(None, (0.0, 0.0), (0.0, 0.0), (0.0, 0.0));
                let worn = self.remote_pointer.borrow().as_ref().map(|(texture, _, hot)| gdk::Cursor::from_texture(texture, hot.0, hot.1, None));
                self.video.stack.set_cursor(worn.as_ref());
            }
            return;
        }
        match crate::capture::Capture::start(&self.window) {
            Ok(capture) => {
                *self.capture.borrow_mut() = Some(capture);
                self.video.stack.set_cursor(gdk::Cursor::from_name("none", None).as_ref());
            }
            Err(e) => self.toast(&format!("The pointer can't be captured: {e}")),
        }
    }

    /// The bar's Pointer Mode button: captured or following this pointer, from now on. The
    /// computer draws a captured pointer into the picture, which it is asked for when a
    /// session starts, so this one starts again.
    pub fn toggle_capture(self: &Rc<Self>) {
        {
            let mut store = self.store.borrow_mut();
            store.settings.input.capture = !store.settings.input.capture;
            store.save_settings();
        }
        self.reconnect();
    }

    /// Ctrl+Alt, pressed and let go with no other key, gives the system's shortcuts back to
    /// this computer, and takes them again. `usage` is the key as it is on this keyboard.
    pub fn chord_key(&self, usage: u16, down: bool) {
        let (ctrl, alt) = (matches!(usage, 0xE0 | 0xE4), matches!(usage, 0xE2 | 0xE6));
        let (mut had_ctrl, mut had_alt, mut spoiled) = self.chord.get();
        if down {
            had_ctrl |= ctrl;
            had_alt |= alt;
            spoiled |= !ctrl && !alt;
            self.chord.set((had_ctrl, had_alt, spoiled));
            return;
        }
        // Let go: the chord is over when nothing is held any more.
        if !self.held.borrow().is_empty() {
            return;
        }
        self.chord.set((false, false, false));
        let (shortcuts, capture) = {
            let store = self.store.borrow();
            (store.settings.shortcuts, store.settings.input.capture)
        };
        if had_ctrl && had_alt && !spoiled && (shortcuts || capture) {
            let released = !self.released.get();
            self.released.set(released);
            self.grab_shortcuts();
            if capture {
                self.hold_pointer(!released);
            }
            self.toast(match (released, capture) {
                (true, true) => "The pointer and shortcuts are back with this computer. Ctrl+Alt gives them to the other again",
                (true, false) => "Shortcuts are back with this computer. Ctrl+Alt sends them to the other again",
                (false, true) => "The pointer is captured. Ctrl+Alt lets it go",
                (false, false) => "Shortcuts go to the other computer",
            });
            if self.args.ui.is_some() {
                println!("~ shortcuts released: {released}");
            }
        }
    }

    /// Super, Alt+Tab and the like go to the other computer while this has focus, if wanted.
    pub fn grab_shortcuts(&self) {
        let Some(top) = self.window.surface().and_downcast::<gdk::Toplevel>() else { return };
        if self.streaming() && self.store.borrow().settings.shortcuts && !self.released.get() {
            top.inhibit_system_shortcuts(None::<&gdk::Event>);
        } else {
            top.restore_system_shortcuts();
        }
    }

    /// End the session and go back to the list. `reason` is shown if there is one.
    pub fn stop(self: &Rc<Self>, reason: Option<&str>) {
        if !self.end(false) {
            return;
        }
        match reason {
            Some(r) => {
                *self.ended.borrow_mut() = r.to_owned();
                if let Some(target) = self.target.borrow().clone() {
                    let why = r.strip_prefix("The connection ended: ").unwrap_or(r);
                    let shown = self.video.shown_total.get() != self.shown_before.get();
                    self.show_page(&status::problem(self, &target, status::ended(why, shown)));
                }
            }
            None => self.ended.borrow_mut().clear(),
        }
    }

    /// End the session; `false` if there was none. `stay`: the window keeps its size and full
    /// screen, because another session is about to start.
    fn end(self: &Rc<Self>, stay: bool) -> bool {
        let Some(session) = self.session.borrow_mut().take() else { return false };
        self.video.free_gl();
        let _ = session.set_sound(false, None);
        let _ = session.set_microphone(false, None);
        session.set_camera(false, None);
        self.hold_pointer(false);
        // (Dropped with the session on the computer's side.)
        self.close_second(false);
        session.client.close();
        if !stay {
            self.view.sound.set_active(false);
            self.view.microphone.set_active(false);
            self.view.camera.set_active(false);
            self.clipboard_on.set(false);
            self.view.show_clipboard(false);
        }
        if let Some(top) = self.window.surface().and_downcast::<gdk::Toplevel>() {
            top.restore_system_shortcuts();
        }
        self.held.borrow_mut().clear();
        if stay {
            self.refull.set(self.window.is_fullscreen());
        } else {
            // Back to the size the list had, if the session made the window larger. Leaving
            // full screen brings its own resize from the compositor, so wait for that first.
            let was = self.front_size.take();
            let app = self.clone();
            let shrink = move || {
                if let Some((w, h)) = was.filter(|_| !app.streaming() && !app.window.is_maximized() && !app.window.is_fullscreen()) {
                    app.window.set_default_size(w, h);
                }
            };
            if self.window.is_fullscreen() {
                self.window.unfullscreen();
                glib::timeout_add_local_once(std::time::Duration::from_millis(250), shrink);
            } else {
                shrink();
            }
        }
        self.window.set_title(Some("remoteman"));
        self.video.detach();
        self.stack.set_visible_child_name("front");
        self.bar_out.set(false);
        self.place_bar();
        true
    }

    /// Start the session again, after a choice that the computer only takes at the start.
    fn reconnect(self: &Rc<Self>) {
        let Some(target) = self.target.borrow().clone() else { return };
        if self.end(true) {
            self.connect(target, false);
        }
    }

    /// The Display menu: where this display sits among the computer's own.
    pub fn set_placement(self: &Rc<Self>, placement: Placement) {
        let Some(target) = self.target.borrow().clone() else { return };
        self.said_placement.set(None);
        self.store.borrow_mut().update(&target.address, |c| c.placement = placement);
        self.reconnect();
    }

    /// The Picture menu: which stream to ask for.
    pub fn set_quality(self: &Rc<Self>, quality: Quality) {
        let Some(target) = self.target.borrow().clone() else { return };
        self.store.borrow_mut().update(&target.address, |c| c.quality = quality);
        self.reconnect();
    }

    pub fn set_figures(&self, on: bool) {
        {
            let mut store = self.store.borrow_mut();
            store.settings.figures = on;
            store.save_settings();
        }
        self.view.show_figures(on);
    }

    /// Share the clipboard with the session's computer, or stop.
    pub fn set_clipboard(self: &Rc<Self>, on: bool) {
        let offered = self.session.borrow().as_ref().is_some_and(|s| s.offers("clipboard"));
        let on = on && offered;
        self.clipboard_on.set(on);
        self.view.show_clipboard(on);
        if let Some(s) = self.session.borrow().as_ref() {
            s.share_clipboard(on);
        }
        if on {
            // What is on this clipboard now goes over, as the computer's comes here.
            self.from_computer.set(None);
            self.copied_here();
        }
    }

    /// This computer's clipboard changed (or sharing has just begun): send text if it holds
    /// any, else a picture. What came from the other computer is not sent back.
    pub fn copied_here(self: &Rc<Self>) {
        if !self.clipboard_on.get() || !self.session.borrow().as_ref().is_some_and(|s| s.offers("clipboard")) {
            return;
        }
        let clipboard = self.window.clipboard();
        let formats = clipboard.formats();
        let app = self.clone();
        if formats.contains_type(glib::Type::STRING) {
            clipboard.read_text_async(gio::Cancellable::NONE, move |text| {
                if let Ok(Some(text)) = text {
                    app.send_copy("text/plain;charset=utf-8", text.as_bytes().to_vec());
                }
            });
        } else if formats.contains_type(gdk::Texture::static_type()) {
            clipboard.read_texture_async(gio::Cancellable::NONE, move |picture| {
                if let Ok(Some(picture)) = picture {
                    app.send_copy("image/png", picture.save_to_png_bytes().to_vec());
                }
            });
        }
    }

    fn send_copy(&self, kind: &str, bytes: Vec<u8>) {
        if self.from_computer.get() == Some(mark_of(kind, &bytes)) || !self.clipboard_on.get() {
            return;
        }
        // Only to a computer that still allows it: its owner may have switched it off since.
        if let Some(s) = self.session.borrow().as_ref().filter(|s| s.offers("clipboard")) {
            s.send_copy(kind, bytes);
        }
    }

    /// Send a file to the session's computer.
    pub fn send_file(&self, path: &std::path::Path) {
        let sent = self.session.borrow().as_ref().map(|s| s.send_file(path));
        match sent {
            Some(Ok(name)) => self.toast(&format!("Sending {name}…")),
            Some(Err(e)) => self.toast(&format!("{} can't be sent: {e}", path.display())),
            None => {}
        }
    }

    /// The computer's owner switched something on or off while this device is connected: the
    /// bar offers what it offers now. A clipboard that was shared, or chosen before it was
    /// allowed, follows; sound and a microphone that are withdrawn stop.
    fn follow_features(&self) {
        let session = self.session.borrow();
        let Some(s) = session.as_ref() else { return };
        if !s.shared.features_changed.swap(false, Ordering::Relaxed) {
            return;
        }
        let was_shared = self.view.clipboard_shown();
        let shares = s.offers("clipboard") && self.clipboard_on.get();
        self.view.offer_sharing(s.offers("clipboard"), s.offers("files"), shares);
        if shares && !was_shared {
            s.share_clipboard(true);
        }
        self.view.offer_sound(s.offers("sound"));
        self.view.offer_microphone(s.offers("mic"));
        self.view.offer_camera(s.offers("camera"));
        if self.args.ui.is_some() {
            println!("~ the computer now offers: clipboard {}, files {}", s.offers("clipboard"), s.offers("files"));
        }
    }

    /// What arrived from the computer since the last frame: copies for this clipboard, and
    /// word of files sent.
    fn arrivals(&self) {
        self.follow_features();
        // Files the computer sent: it is told what became of each, and so is the person here.
        let received = self.session.borrow().as_ref().map(|s| std::mem::take(&mut *s.shared.received.lock().unwrap())).unwrap_or_default();
        for (id, outcome) in received {
            if let Some(s) = self.session.borrow().as_ref() {
                s.client.send_message(remoteman_core::Message::FileResult { id, ok: outcome.is_ok(), message: match &outcome { Ok(at) => at.display().to_string(), Err(why) => why.clone() } });
            }
            match outcome {
                Ok(at) => {
                    self.toast(&format!("A file from the computer: {}", at.display()));
                    if self.args.ui.is_some() {
                        println!("~ received {}", at.display());
                    }
                }
                Err(why) => self.toast(&format!("A file from the computer didn't arrive: {why}")),
            }
        }
        // A camera that couldn't be opened: say why, and let its button out (which tells the
        // computer it is off again).
        let failed = self.session.borrow().as_ref().and_then(|s| s.shared.camera_failed.lock().unwrap().take());
        if let Some(why) = failed {
            self.toast(&format!("The camera can't be used: {why}"));
            self.view.camera.set_active(false);
        }
        // Sharp text (4:4:4) asked for, and the computer sends 4:2:0 all the same (its encoder
        // has no 4:4:4: only NVIDIA's do): say so, once a session, since the Picture menu still
        // says sharp.
        let chose = self.session.borrow().as_ref().and_then(|s| s.shared.stream_mode.lock().unwrap().take());
        if let Some(mode) = chose {
            let address = self.target.borrow().as_ref().map(|t| t.address.clone());
            let wanted = address.and_then(|a| self.decoders(self.choices(&a).1).first().copied());
            if wanted.is_some_and(|w| w.chroma == Chroma::C444) && mode.chroma != Chroma::C444 && !self.said_no_444.replace(true) {
                self.toast(&format!("This computer can't send 4:4:4 for sharp text, so the picture is {}", mode_name(&mode)));
            }
        }
        let (copies, results) = match self.session.borrow().as_ref() {
            Some(s) => (std::mem::take(&mut *s.shared.copies.lock().unwrap()), std::mem::take(&mut *s.shared.results.lock().unwrap())),
            None => return,
        };
        // Only the newest copy matters.
        if let (Some((kind, bytes)), true) = (copies.into_iter().last(), self.clipboard_on.get()) {
            self.from_computer.set(Some(mark_of(&kind, &bytes)));
            let clipboard = self.window.clipboard();
            if kind.starts_with("text/plain") {
                clipboard.set_text(&String::from_utf8_lossy(&bytes));
            } else if kind == "image/png" {
                let content = gdk::ContentProvider::for_bytes("image/png", &glib::Bytes::from_owned(bytes));
                let _ = clipboard.set_content(Some(&content));
            }
        }
        for (ok, said) in results {
            self.toast(&if ok { format!("Sent: it is at {said}") } else { format!("The file wasn't taken: {said}") });
        }
    }

    /// Once per frame of this window: show the newest picture, and notice the session ending.
    /// The pictures whose frames GTK now knows the presentation time of: from their frame's
    /// arrival to then. (GTK has it from the compositor's presentation feedback; a compositor
    /// that doesn't give it leaves it at 0, and those are only counted.)
    fn presented(&self) {
        let Some(clock) = self.window.frame_clock() else { return };
        let mut pending = self.to_screen_pending.borrow_mut();
        while let Some(&(counter, arrived)) = pending.front() {
            let Some(timings) = clock.timings(counter) else {
                // Too old for the clock to keep: never to be known.
                pending.pop_front();
                self.unpresented.set(self.unpresented.get() + 1);
                continue;
            };
            if !timings.is_complete() {
                break;
            }
            pending.pop_front();
            match timings.presentation_time() {
                0 => self.unpresented.set(self.unpresented.get() + 1),
                shown => self.to_screen.borrow_mut().push((shown - arrived) as f64 / 1000.0),
            }
        }
    }

    /// From arrival to the screen since last asked: median, 95th percentile and most (ms), how
    /// many, and how many had no presentation time.
    fn to_screen_figures(&self) -> String {
        let mut v = self.to_screen.replace(Vec::new());
        let missing = self.unpresented.replace(0);
        if v.is_empty() {
            return format!("no picture timed to the screen ({missing} without a presentation time)");
        }
        v.sort_by(f64::total_cmp);
        let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        format!("{:.1} / {:.1} / {:.1} ms from arrival to the screen (median / 95th / most, {} pictures, {missing} without a presentation time)", at(0.5), at(0.95), v[v.len() - 1], v.len())
    }

    fn tick(self: &Rc<Self>) {
        // How long since this window's last frame: the longest is in the log.
        let now = std::time::Instant::now();
        if let Some(before) = self.last_tick.replace(Some(now)) {
            self.tick_gap_max.set(self.tick_gap_max.get().max((now - before).as_micros() as u32));
        }
        self.arrivals();
        self.tick_second();
        self.presented();
        // A captured pointer's movement since the last frame.
        let moved = self.capture.borrow_mut().as_mut().map(|c| c.take());
        if let Some(((dx, dy), _)) = moved {
            if dx != 0.0 || dy != 0.0 {
                let so_far = self.moved.get();
                self.moved.set((so_far.0 + dx, so_far.1 + dy));
                self.send(Event::PointerBy { dx: dx as f32, dy: dy as f32 });
            }
        }
        // A decoder that takes frames and gives no pictures gets a keyframe, this very frame.
        if let Some(s) = self.session.borrow().as_ref() {
            if s.shared.stuck.swap(false, Ordering::Relaxed) {
                eprintln!("remoteman: the decoder took frames and gave no picture: asking the computer for a keyframe");
                s.client.send_message(remoteman_core::Message::Keyframe);
            }
        }
        // For tests: a computer whose first picture takes this many seconds to come.
        let held = std::env::var("REMOTEMAN_TEST_SLOW_PICTURE").ok().and_then(|v| v.parse::<f32>().ok()).is_some_and(|secs| self.tick_started.get().is_none_or(|t| t.elapsed().as_secs_f32() < secs));
        if self.tick_started.get().is_none() && self.session.borrow().is_some() {
            self.tick_started.set(Some(std::time::Instant::now()));
        }
        let (picture, closed, cursor) = match self.session.borrow().as_ref() {
            Some(s) => (if held { None } else { s.shared.picture.lock().unwrap().take() }, s.shared.closed.lock().unwrap().clone(), s.shared.cursor.lock().unwrap().take()),
            None => return,
        };
        let captured = self.capture.borrow().is_some();
        if let Some(c) = cursor {
            // The other computer's cursor becomes this window's own pointer, so it moves with
            // the hand and not a pipeline's delay later. Its image is in the other display's
            // pixels; GDK counts in this one's, so it is scaled to match.
            let texture = (c.width > 0).then(|| gdk::MemoryTexture::new(c.width as i32, c.height as i32, gdk::MemoryFormat::R8g8b8a8Premultiplied, &glib::Bytes::from_owned(c.rgba), c.width as usize * 4).upcast::<gdk::Texture>());
            *self.remote_pointer.borrow_mut() = texture.clone().map(|t| (t, (c.width, c.height), (c.hot_x, c.hot_y)));
            // (A captured pointer has no place of its own to wear it: see below.)
            if !captured {
                let pointer = match &texture {
                    Some(t) => Some(gdk::Cursor::from_texture(t, c.hot_x, c.hot_y, None)),
                    None => gdk::Cursor::from_name("none", None),
                };
                self.video.stack.set_cursor(pointer.as_ref());
            }
        }
        // A captured pointer is where the other computer says its cursor is, so that is where
        // it is drawn: over the picture, at once, not in the picture a pipeline's delay later.
        let at = self.session.borrow().as_ref().and_then(|s| s.shared.cursor_at.lock().unwrap().take());
        if at.is_some() {
            self.remote_at.set(at);
        }
        if captured {
            let drawn = self.remote_pointer.borrow();
            match (drawn.as_ref(), self.remote_at.get()) {
                (Some((texture, size, hot)), Some((x, y, true))) => {
                    if let Some((px, py, k)) = self.video.spot(x, y) {
                        self.view.draw_pointer(Some(texture), (size.0 as f64 * k, size.1 as f64 * k), (hot.0 as f64 * k, hot.1 as f64 * k), (px, py));
                    }
                }
                _ => self.view.draw_pointer(None, (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)),
            }
        }
        if let Some(p) = picture {
            // When its frame arrived, to be set against when the frame that shows it reaches
            // the screen (GTK's frame timings say so a few frames later).
            if let Some(arrived) = self.session.borrow().as_ref().and_then(|s| s.shared.picture_arrived.lock().unwrap().take())
                && let Some(clock) = self.window.frame_clock()
            {
                let mut pending = self.to_screen_pending.borrow_mut();
                pending.push_back((clock.frame_counter(), arrived));
                while pending.len() > 64 {
                    pending.pop_front();
                }
            }
            // How long it waited for this window to take it.
            if let Some(at) = self.session.borrow().as_ref().and_then(|s| s.shared.picture_at.lock().unwrap().take()) {
                self.wait_max.set(self.wait_max.get().max(at.elapsed().as_micros() as u32));
            }
            // A picture: whatever the computer was doing before it let this device in is over.
            // (Not sooner: a computer that is logging in answers the hello and then closes.)
            self.logging_in.set(0);
            self.view.await_picture(None);
            // And a password that got this device in is one worth keeping, if that was asked.
            if let Some(used) = self.unlocking.borrow_mut().take() {
                if used.remember && !used.kept {
                    let name = self.target.borrow().as_ref().map(|t| t.name.clone()).unwrap_or_default();
                    let done = crate::keyring::keep(&used.computer, &name, &used.password);
                    if self.args.ui.is_some() {
                        println!("~ password kept in the keyring: {done}");
                    }
                }
            }
            self.video.show(p);
        }
        if let Some(reason) = closed {
            // Looking at the window with a stand-in host, whose frames are not video: stay.
            if self.args.ui.is_some() && reason.starts_with("decode") {
                return;
            }
            self.stop(Some(&format!("The connection ended: {reason}")));
        }
    }

    /// Once a second: the figures over the picture.
    fn second(&self) {
        let began = std::time::Instant::now();
        self.second_inner();
        self.second_max.set(self.second_max.get().max(began.elapsed().as_micros() as u32));
    }

    fn second_inner(&self) {
        let session = self.session.borrow();
        let Some(s) = session.as_ref() else { return };
        let stats = s.client.stats();
        let shown = self.video.shown.replace(0);
        let decoder = s.shared.decoder.lock().unwrap().clone();
        let decoded = s.shared.decoded.swap(0, Ordering::Relaxed);
        let age = s.shared.age_us.load(Ordering::Relaxed) as f64 / 1000.0;
        let decode = s.shared.decode_us_max.swap(0, Ordering::Relaxed) as f64 / 1000.0;
        let replaced = s.shared.replaced.load(Ordering::Relaxed);
        let round_trip = stats.round_trip_us as f64 / 1000.0;
        if self.args.quit_after.is_some() {
            let line = format!(
                "{} · {}\n{} shown, {} decoded a second · {:.1} ms old · decode up to {:.1} ms\n{} lost, {} replaced unseen · round trip {:.1} ms",
                decoder,
                self.video.path.get(),
                shown,
                decoded,
                age,
                decode,
                stats.lost,
                replaced,
                round_trip,
            );
            println!("{} | drawn {}", line.replace('\n', " | "), self.video.drawn.replace(0));
        }
        let megabits = s.shared.bytes.swap(0, Ordering::Relaxed) as f64 * 8.0 / 1e6;
        self.follow_window();
        // Every ten seconds, to the log (the journal, when started from the desktop): what a
        // report of "it got stuck" or "it is slow" can be checked against afterwards. Numbers
        // only, nothing of what is on the screen.
        let tick = self.log_tick.get() + 1;
        self.log_tick.set(tick);
        self.shown_window.set(self.shown_window.get() + shown);
        self.drawn_window.set(self.drawn_window.get() + shown);
        if tick % 10 == 0 {
            eprintln!(
                "remoteman: {decoder} via {}: in ten seconds {} frames came, {} went to the decoder, {} pictures came out, {} were shown, {} input events were sent; the last second {megabits:.1} Mbit/s, {age:.1} ms old, decode up to {decode:.1} ms; in all {} lost, {replaced} replaced unseen, {} keyframes asked; round trip {round_trip:.1} ms",
                self.video.path.get(),
                s.shared.handed.swap(0, Ordering::Relaxed),
                s.shared.fed.swap(0, Ordering::Relaxed),
                s.shared.pictures.swap(0, Ordering::Relaxed),
                self.shown_window.replace(0),
                self.inputs.replace(0),
                stats.lost,
                stats.keyframe_requests
            );
            // Where a stall would show: the longest wait between two frames from the computer,
            // the longest a decoded picture waited for the window, the longest between two
            // frames of this window, and the longest the window's loop went without a turn.
            eprintln!(
                "remoteman: longest waits in those ten seconds: {:.0} ms between frames arriving, {:.1} ms from decoded to taken by the window, {:.0} ms between the window's own frames, {:.0} ms for a turn of the window's loop",
                s.shared.frame_gap_max.swap(0, Ordering::Relaxed) as f64 / 1000.0,
                self.wait_max.replace(0) as f64 / 1000.0,
                self.tick_gap_max.replace(0) as f64 / 1000.0,
                self.loop_gap_max.replace(0) as f64 / 1000.0,
            );
            let drawn = self.video.drawn.get().max(1) as f64;
            eprintln!(
                "remoteman: drawing a picture took {:.1} ms on average and {:.1} ms at most; the once-a-second work took {:.1} ms at most",
                self.video.render_sum.replace(0) as f64 / 1000.0 / self.drawn_window.replace(0).max(1) as f64,
                self.video.render_max.replace(0) as f64 / 1000.0,
                self.second_max.replace(0) as f64 / 1000.0,
            );
            let _ = drawn;
            eprintln!("remoteman: in those ten seconds, {}", self.to_screen_figures());
        }
        self.view.figures.set(&[
            shown.to_string(),
            decoded.to_string(),
            format!("{age:.1} ms"),
            format!("{decode:.1} ms"),
            format!("{megabits:.1} Mb/s"),
            format!("{round_trip:.1} ms"),
            stats.lost.to_string(),
            replaced.to_string(),
            self.video.path.get().to_owned(),
            decoder,
        ]);
        self.view.set_format(*s.shared.format.lock().unwrap());
    }

    /// The menu behind the three lines, the same on every page.
    pub fn main_menu(&self) -> gtk::MenuButton {
        let menu = gio::Menu::new();
        menu.append(Some("Preferences"), Some("win.preferences"));
        menu.append(Some("About remoteman"), Some("win.about"));
        gtk::MenuButton::builder().icon_name("open-menu-symbolic").tooltip_text("Main Menu").menu_model(&menu).primary(true).build()
    }
}

pub fn build(application: &adw::Application, args: Args) {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(STYLE);
    if let Some(display) = gdk::Display::default() {
        // Above the user's own CSS (a theme in ~/.config/gtk-4.0/gtk.css), which would
        // otherwise win over this whatever its rules say: everything here is for this app's
        // own widgets only.
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
    }
    if args.ui.is_some() {
        // For pictures of the window: nothing caught half way through a transition.
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_enable_animations(false);
        }
    }

    let store = Store::load(&args.state);
    // With a computer on the command line the window opens for its picture; otherwise for the list.
    let (width, height) = if args.host.is_some() { (1280, 800) } else { (900, 680) };
    let window = adw::ApplicationWindow::builder().application(application).title("remoteman").default_width(width).default_height(height).build();
    // The bar's own colours follow light and dark by this class (see STYLE): the CSS media
    // query for it doesn't follow libadwaita's own choice everywhere.
    let style = adw::StyleManager::default();
    let shade = |w: &adw::ApplicationWindow, dark: bool| if dark { w.add_css_class("rm-dark") } else { w.remove_css_class("rm-dark") };
    shade(&window, style.is_dark());
    style.connect_dark_notify({
        let window = window.downgrade();
        move |s| {
            if let Some(w) = window.upgrade() {
                shade(&w, s.is_dark());
            }
        }
    });

    let video = Video::new(args.dump.clone());
    let list = computers::build();
    let nav = adw::NavigationView::new();
    nav.add(&list.page);
    let view = session::build(&video);
    let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
    stack.add_named(&nav, Some("front"));
    stack.add_named(&view.page, Some("stream"));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&stack));
    window.set_content(Some(&toasts));

    let hover_bar = args.hover_bar.unwrap_or(store.settings.hover_bar);
    let app = Rc::new(App {
        app: application.clone(),
        window: window.clone(),
        toasts,
        stack,
        nav,
        store: RefCell::new(store),
        list,
        view,
        video,
        session: RefCell::new(None),
        clipboard_on: Cell::new(false),
        from_computer: Cell::new(None),
        target: RefCell::new(None),
        attempt: Cell::new(0),
        hover_bar: Cell::new(hover_bar),
        log_tick: Cell::new(0),
        tick_started: Cell::new(None),
        shown_window: Cell::new(0),
        last_tick: Cell::new(None),
        tick_gap_max: Cell::new(0),
        wait_max: Cell::new(0),
        to_screen_pending: RefCell::new(std::collections::VecDeque::new()),
        to_screen: RefCell::new(Vec::new()),
        unpresented: Cell::new(0),
        loop_gap_max: Cell::new(0),
        second_max: Cell::new(0),
        drawn_window: Cell::new(0),
        inputs: Cell::new(0),
        asked: Cell::new(None),
        wanted: Cell::new((0, 0)),
        bar_out: Cell::new(false),
        released: Cell::new(false),
        chord: Cell::new((false, false, false)),
        nearby: RefCell::new(Vec::new()),
        pairing: Default::default(),
        unlock: RefCell::new(None),
        logging_in: Cell::new(0),
        unlocking: RefCell::new(None),
        second: RefCell::new(None),
        pointer_on: Cell::new(0),
        capture: RefCell::new(None),
        moved: Cell::new((0.0, 0.0)),
        remote_pointer: RefCell::new(None),
        remote_at: Cell::new(None),
        fingers: RefCell::new(Vec::new()),
        said_placement: Cell::new(args.placement),
        reach: RefCell::new(HashMap::new()),
        ended: RefCell::new(String::new()),
        held: RefCell::new(HashSet::new()),
        front_size: Cell::new(None),
        refull: Cell::new(false),
        shown_before: Cell::new(0),
        said_no_444: Cell::new(false),
        args: args.clone(),
    });

    let action = |name: &str, run: fn(&Rc<App>)| {
        let a = gio::SimpleAction::new(name, None);
        let app = app.clone();
        a.connect_activate(move |_, _| run(&app));
        window.add_action(&a);
    };
    action("preferences", prefs::preferences);
    action("about", |app| {
        let about = adw::AboutDialog::builder().application_name("remoteman").version(env!("CARGO_PKG_VERSION")).comments("See and use another computer's screen from this one.").build();
        about.present(Some(&app.window));
    });

    computers::wire(&app);
    if FEATURES.discovery {
        crate::nearby::watch(&app);
    }
    session::wire(&app);
    // Whatever is copied on this computer while the clipboard is shared goes to the other.
    window.clipboard().connect_changed({
        let app = app.clone();
        move |_| app.copied_here()
    });
    computers::refresh(&app);

    window.connect_fullscreened_notify({
        let app = app.clone();
        move |w| {
            app.view.set_fullscreen(w.is_fullscreen());
            app.place_bar();
        }
    });
    // A turn of the loop every 10 ms, to see when it doesn't get one.
    glib::timeout_add_local(std::time::Duration::from_millis(10), {
        let app = app.clone();
        let mut before = std::time::Instant::now();
        move || {
            let now = std::time::Instant::now();
            app.loop_gap_max.set(app.loop_gap_max.get().max((now - before).as_micros() as u32));
            before = now;
            glib::ControlFlow::Continue
        }
    });
    window.add_tick_callback({
        let app = app.clone();
        move |_, _| {
            app.tick();
            glib::ControlFlow::Continue
        }
    });
    glib::timeout_add_seconds_local(1, {
        let app = app.clone();
        move || {
            app.second();
            glib::ControlFlow::Continue
        }
    });
    window.connect_close_request({
        let app = app.clone();
        move |_| {
            app.stop(None);
            glib::Propagation::Proceed
        }
    });

    window.present();
    match &args.host {
        // A computer on the command line: connect at once.
        Some(host) => {
            let address = crate::store::with_port(host);
            let target = app.target_of(&address);
            app.connect(target, args.pair);
        }
        None if args.pair => pair::open(&app, None, false),
        None => {}
    }
    if let Some(secs) = args.quit_after {
        let app = app.clone();
        glib::timeout_add_seconds_local_once(secs, move || {
            let lost = app.session.borrow().as_ref().map(|s| s.client.stats().lost);
            println!("pictures shown {}; frames lost {:?}; ended with: {}", app.video.shown_total.get(), lost, app.ended.borrow());
            app.stop(None);
            app.app.quit();
        });
    }
    if let Some(script) = args.ui.clone() {
        shot::run(&app, script);
    }
}

/// A mark of a copy, to tell it from the next one.
fn mark_of(kind: &str, bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (kind, bytes).hash(&mut h);
    h.finish()
}
