//! Keys and the pointer, to the other computer, from a thread of their own.
//!
//! GPUI names keys by what they type, not where they are, and a remote desktop needs the key's
//! place on the keyboard (the other computer applies its own layout). So the viewer has its own
//! `wl_keyboard` and `wl_pointer` on GPUI's Wayland connection, with a queue of their own read on
//! this thread: the compositor sends a client's input to every keyboard and pointer it has, so
//! these get the same events GPUI's do, with the key's evdev code. Each goes straight to the
//! session's connection from here, without waiting for the window's thread.
//!
//! The same connection holds the pointer in the window when that is wanted (pointer-constraints,
//! with relative-pointer for its movement) and keeps the desktop's own shortcuts for the session
//! (keyboard-shortcuts-inhibit). Ctrl+Alt, pressed and let go with nothing else, gives both back
//! and takes them again. F11 is the window's: full screen.
//!
//! The window's thread says what is going on through [`STATE`]: the session, where the picture
//! is, whether the bar or a menu is in the way.
//!
//! Over the picture this pointer wears the computer's pointer, which the computer sends apart from
//! the picture ([`remote_shape`]): it moves with the hand, not a picture's delay later. GPUI hides
//! its own pointer there and sets it again when the pointer comes in or crosses into the picture,
//! so this one is put on again a moment after any change, and now and then while it moves.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use remoteman_core::wan_input::WanPointerCoalescer;
use remoteman_core::{Button, Client, CursorShape, Event};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::{self, ZwpLockedPointerV1};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{self, ZwpPointerConstraintsV1};
use wayland_protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
use wayland_protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_v1::{self, ZwpRelativePointerV1};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

use crate::store::Input;

/// Where a session's input goes, and how.
pub struct Target {
    /// The session's connection: weak, so that ending the session closes it.
    pub client: Weak<Client>,
    /// What the computer runs (for the Ctrl/Command swap).
    pub os: String,
    pub input: Input,
    /// The desktop's shortcuts go to the computer.
    pub shortcuts: bool,
}

/// A rectangle in the window's logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    fn holds(&self, x: f64, y: f64) -> bool {
        let (x, y) = (x as f32, y as f32);
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
}

/// What the window's thread tells the input thread, and back.
#[derive(Default)]
pub struct State {
    pub target: Option<Target>,
    /// The picture, as shown in the window.
    pub picture: Rect,
    /// The bar, while it is drawn over the picture (nothing goes to the computer there).
    pub bar: Option<Rect>,
    /// Nothing of the app's own (a dialog, a menu) is in front of the session.
    pub forwarding: bool,
}

pub static STATE: Mutex<State> = Mutex::new(State { target: None, picture: Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, bar: None, forwarding: false });
/// F11 was pressed: the window's thread toggles full screen.
pub static FULLSCREEN_ASKED: AtomicBool = AtomicBool::new(false);
/// The pointer is held in the window now, and the desktop's shortcuts given back (Ctrl+Alt).
pub static CAPTURED: AtomicBool = AtomicBool::new(false);
pub static RELEASED: AtomicBool = AtomicBool::new(false);

/// The computer's pointer, as it sends it apart from the picture.
struct Remote {
    /// Counts the shapes, so a new one is told from the one worn.
    shape_count: u64,
    /// `None` while the computer shows no pointer image.
    shape: Option<CursorShape>,
    /// The computer says its pointer is on the display shown.
    visible: bool,
    /// The display's width in its pixels, which the shape is in.
    width: u32,
}

static REMOTE: Mutex<Remote> = Mutex::new(Remote { shape_count: 0, shape: None, visible: true, width: 0 });

/// The computer's pointer looks like this now (from the session's thread).
pub fn remote_shape(shape: &CursorShape) {
    if std::env::var_os("REMOTEMAN_DEBUG").is_some() {
        eprintln!("input: the computer's pointer is {}x{}, its point at {},{}", shape.width, shape.height, shape.hot_x, shape.hot_y);
    }
    {
        let mut r = REMOTE.lock().unwrap();
        r.shape_count += 1;
        r.shape = (shape.width > 0 && shape.height > 0 && shape.rgba.len() >= (shape.width * shape.height * 4) as usize).then(|| shape.clone());
    }
    wake();
}

/// Whether the computer's pointer is on the display shown (it hides it while typing, in a video).
pub fn remote_visible(visible: bool) {
    let was = std::mem::replace(&mut REMOTE.lock().unwrap().visible, visible);
    if was != visible {
        wake();
    }
}

/// The display shown is this many of its pixels wide (a new stream).
pub fn remote_width(width: u32) {
    REMOTE.lock().unwrap().width = width;
    wake();
}

/// What this pointer wears over the picture.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Wear {
    Nothing,
    /// The computer's pointer: which shape, at what size in the window's logical pixels.
    Shape { count: u64, width: i32, height: i32 },
}

/// The input thread's connection and queue, for [`wake`].
static WAKE: Mutex<Option<(Connection, QueueHandle<Thread>)>> = Mutex::new(None);

/// Shared RTT-adaptive pointer coalescer and wake condition for flushing trailing motion.
///
/// Lock ordering invariant: whenever both [`STATE`] and [`COALESCER`] are needed, always look up
/// `Arc<Client>` from [`STATE`] and release [`STATE`] BEFORE locking [`COALESCER`].
static COALESCER: LazyLock<(Mutex<DirectWireInput>, Condvar)> =
    LazyLock::new(|| (Mutex::new(DirectWireInput::default()), Condvar::new()));

/// Sink abstraction over [`Client`] so DirectWire pointer coalescing, FPS datagram routing,
/// and 0 µs pre-edge flushing can be unit-tested without Wayland or a live QUIC socket.
trait PointerSink {
    fn send_event(&mut self, event: Event);
    fn send_fps_relative(&mut self, dx: f32, dy: f32);
}

struct ClientSink<'a>(&'a Client);

impl PointerSink for ClientSink<'_> {
    fn send_event(&mut self, event: Event) {
        if std::env::var_os("REMOTEMAN_DEBUG").is_some() {
            eprintln!("input: {event:?}");
        }
        self.0.send(event);
    }

    fn send_fps_relative(&mut self, dx: f32, dy: f32) {
        if std::env::var_os("REMOTEMAN_DEBUG").is_some() {
            eprintln!("input: PointerByFps {{ dx: {dx}, dy: {dy} }}");
        }
        self.0.pointer_by_fps(dx, dy);
    }
}

#[derive(Default)]
struct DirectWireInput {
    coalescer: WanPointerCoalescer,
}

impl DirectWireInput {
    fn set_rtt_us(&mut self, rtt_us: u64) {
        self.coalescer.set_rtt_us(rtt_us);
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.coalescer.next_deadline()
    }

    fn reset(&mut self) {
        self.coalescer.reset();
    }

    fn push_relative(&mut self, dx: f32, dy: f32, now: Instant, sink: &mut impl PointerSink) -> bool {
        if let Some((emitted_dx, emitted_dy)) = self.coalescer.push_relative(dx, dy, now) {
            sink.send_fps_relative(emitted_dx, emitted_dy);
        }
        self.coalescer.has_pending()
    }

    fn push_absolute(&mut self, x: f32, y: f32, now: Instant, sink: &mut impl PointerSink) -> bool {
        if let Some((emitted_x, emitted_y)) = self.coalescer.push_absolute(x, y, now) {
            sink.send_event(Event::PointerTo { x: emitted_x, y: emitted_y });
        }
        self.coalescer.has_pending()
    }

    fn flush_all(&mut self, now: Instant, sink: &mut impl PointerSink) {
        if let Some((dx, dy)) = self.coalescer.flush_relative(now) {
            sink.send_fps_relative(dx, dy);
        }
        if let Some((x, y)) = self.coalescer.flush_absolute(now) {
            sink.send_event(Event::PointerTo { x, y });
        }
    }

    fn flush_before_button(
        &mut self,
        held: bool,
        place: Option<(f32, f32)>,
        button: Button,
        down: bool,
        now: Instant,
        sink: &mut impl PointerSink,
    ) {
        if let Some((dx, dy)) = self.coalescer.flush_relative(now) {
            sink.send_fps_relative(dx, dy);
        }
        if !held
            && let Some((x, y)) = place
            && let Some((emitted_x, emitted_y)) = self.coalescer.push_absolute(x, y, now)
        {
            sink.send_event(Event::PointerTo { x: emitted_x, y: emitted_y });
        }
        if let Some((x, y)) = self.coalescer.flush_absolute(now) {
            sink.send_event(Event::PointerTo { x, y });
        }
        sink.send_event(Event::Button { button, down });
    }

    fn flush_before_event(&mut self, event: Event, now: Instant, sink: &mut impl PointerSink) {
        self.flush_all(now, sink);
        sink.send_event(event);
    }

    fn poll_due(&mut self, now: Instant, sink: &mut impl PointerSink) {
        let (rel, abs) = self.coalescer.poll_due(now);
        if let Some((dx, dy)) = rel {
            sink.send_fps_relative(dx, dy);
        }
        if let Some((x, y)) = abs {
            sink.send_event(Event::PointerTo { x, y });
        }
    }
}

/// Effective path RTT in microseconds for [`Client`], ignoring stale connect-burst P50 spikes
/// on a verified healthy LAN link while preserving real WAN P50 and sustained LAN congestion.
pub fn live_rtt_us(client: &Client) -> u64 {
    let ws = client.wan_stats();
    let latest_us = client.latest_round_trip_us().map_or(0, u64::from);
    let min_us = if ws.rtt_min_us > 0 { ws.rtt_min_us } else { u64::from(client.stats().round_trip_us) };
    remoteman_core::wan_input::effective_rtt_us(min_us, ws.rtt_p50_us, latest_us)
}

fn current_client() -> Option<Arc<Client>> {
    STATE.lock().unwrap().target.as_ref().and_then(|t| t.client.upgrade())
}

/// Update the pointer coalescer's RTT estimate in microseconds.
pub fn set_rtt_us(rtt_us: u64) {
    let (lock, cv) = &*COALESCER;
    let mut dw = lock.lock().unwrap();
    dw.set_rtt_us(rtt_us);
    if dw.next_deadline().is_some() {
        cv.notify_one();
    }
}

/// Flush any buffered pointer motion whose coalescing interval has elapsed.
/// Called both by the viewer's frame tick and by the coalescer's deadline thread so trailing
/// motion is never stranded when the hand stops moving.
pub fn poll_coalescer() {
    let Some(client) = current_client() else {
        COALESCER.0.lock().unwrap().reset();
        return;
    };
    let mut dw = COALESCER.0.lock().unwrap();
    let rtt = live_rtt_us(&client);
    if rtt > 0 {
        dw.set_rtt_us(rtt);
    }
    dw.poll_due(Instant::now(), &mut ClientSink(&client));
}

/// Immediately flush any buffered relative or absolute pointer motion (0 µs wait).
pub fn flush_pointer() {
    let Some(client) = current_client() else {
        COALESCER.0.lock().unwrap().reset();
        return;
    };
    let mut dw = COALESCER.0.lock().unwrap();
    dw.flush_all(Instant::now(), &mut ClientSink(&client));
}

/// Clear all buffered pointer motion and deduplication state (on session end).
pub fn reset_coalescer() {
    COALESCER.0.lock().unwrap().reset();
}

/// Have the input thread look at [`STATE`] now (a session began or ended, a setting changed):
/// it otherwise looks when input comes.
pub fn wake() {
    if let Some((connection, qh)) = WAKE.lock().unwrap().as_ref() {
        connection.display().sync(qh, ());
        let _ = connection.flush();
    }
}

const KEY_F11: u32 = 87;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;

struct Thread {
    qh: QueueHandle<Thread>,
    seat: WlSeat,
    window: WlSurface,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    constraints: Option<ZwpPointerConstraintsV1>,
    relative_manager: Option<ZwpRelativePointerManagerV1>,
    inhibit_manager: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    locked: Option<(ZwpLockedPointerV1, ZwpRelativePointerV1)>,
    inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    /// The window has the keyboard; the pointer is over it, and where.
    focused: bool,
    over: bool,
    at: (f64, f64),
    pointer_serial: u32,
    /// The pointer's last coming into a surface of this client's: a new pointer image needs it.
    enter_serial: u32,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    viewporter: Option<WpViewporter>,
    /// The surface the computer's pointer is drawn on, and the buffer it shows.
    worn_surface: Option<(WlSurface, Option<WpViewport>)>,
    worn_buffer: Option<(u64, WlBuffer)>,
    /// The size the surface was last shown at, and its point.
    worn_size: (i32, i32, i32, i32),
    /// What was put on last, and when; `None` while GPUI has the pointer (off the picture).
    worn: Option<(Wear, Instant)>,
    /// Usages the computer was told are down.
    held: HashSet<u16>,
    /// Mouse buttons the computer was told are down.
    held_buttons: HashSet<Button>,
    /// The escape chord: Ctrl, Alt, and Shift held (checked on raw pre-mapped HID usages),
    /// and whether any other key or pointer action spoiled it.
    chord: (bool, bool, bool, bool),
    /// Scrolling in this frame: in notches (wheel, 120ths) or in pixels (touchpad).
    notches: (i32, i32),
    pixels: (f64, f64),
    was_session: bool,
}

/// Start reading input for `window`. Nothing on X11.
pub fn start(window: &gpui::Window) {
    // Once: a second reader would send everything twice.
    static STARTED: AtomicBool = AtomicBool::new(false);
    if gpui::guess_compositor() != "Wayland" || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some((connection, surface)) = (|| {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else { return None };
        let RawWindowHandle::Wayland(surface) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
        // SAFETY: GPUI's `wl_display`, which outlives the window; in guest mode it isn't closed
        // when this goes.
        let backend = unsafe { wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast()) };
        Some((Connection::from_backend(backend), surface.surface.as_ptr() as usize))
    })() else {
        return;
    };
    let _ = std::thread::Builder::new().name("input-coalesce".into()).spawn(|| {
        let (lock, cv) = &*COALESCER;
        loop {
            let next_deadline = { lock.lock().unwrap().next_deadline() };
            match next_deadline {
                None => {
                    let mut dw = lock.lock().unwrap();
                    while dw.next_deadline().is_none() {
                        dw = cv.wait(dw).unwrap();
                    }
                }
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        poll_coalescer();
                    } else {
                        let wait = deadline.saturating_duration_since(now);
                        let dw = lock.lock().unwrap();
                        let _ = cv.wait_timeout(dw, wait).unwrap();
                    }
                }
            }
        }
    });
    let started = std::thread::Builder::new().name("input".into()).spawn(move || {
        let Ok((globals, mut queue)) = registry_queue_init::<Thread>(&connection) else { return };
        let qh = queue.handle();
        *WAKE.lock().unwrap() = Some((connection.clone(), qh.clone()));
        // SAFETY: the window's `wl_surface`, GPUI's, alive while the window is (and the process
        // ends with the window); checked against the interface.
        let Ok(id) = (unsafe { wayland_backend::client::ObjectId::from_ptr(WlSurface::interface(), surface as *mut _) }) else { return };
        let Ok(window) = WlSurface::from_id(&connection, id) else { return };
        let Ok(seat) = globals.bind::<WlSeat, _, _>(&qh, 1..=9, ()) else { return };
        let mut me = Thread {
            constraints: globals.bind(&qh, 1..=1, ()).ok(),
            relative_manager: globals.bind(&qh, 1..=1, ()).ok(),
            inhibit_manager: globals.bind(&qh, 1..=1, ()).ok(),
            compositor: globals.bind(&qh, 1..=4, ()).ok(),
            shm: globals.bind(&qh, 1..=1, ()).ok(),
            viewporter: globals.bind(&qh, 1..=1, ()).ok(),
            worn_surface: None,
            worn_buffer: None,
            worn_size: (0, 0, 0, 0),
            worn: None,
            enter_serial: 0,
            qh,
            seat,
            window,
            keyboard: None,
            pointer: None,
            locked: None,
            inhibitor: None,
            focused: false,
            over: false,
            at: (0.0, 0.0),
            pointer_serial: 0,
            held: HashSet::new(),
            held_buttons: HashSet::new(),
            chord: (false, false, false, false),
            notches: (0, 0),
            pixels: (0.0, 0.0),
            was_session: false,
        };
        while queue.blocking_dispatch(&mut me).is_ok() {
            me.follow();
            let _ = connection.flush();
        }
    });
    if let Err(e) = started {
        eprintln!("remoteman: input can't be read: {e}");
    }
}

impl Thread {
    /// Immediately flush any buffered pointer motion (0 µs wait) and send `event` under the
    /// coalescer lock so trailing motion can never be reordered after a key, button, or scroll edge.
    fn flush_and_send(&self, event: Event) {
        let Some(c) = current_client() else { return };
        let mut dw = COALESCER.0.lock().unwrap();
        let rtt = live_rtt_us(&c);
        if rtt > 0 {
            dw.set_rtt_us(rtt);
        }
        dw.flush_before_event(event, Instant::now(), &mut ClientSink(&c));
    }

    fn push_relative(&self, dx: f32, dy: f32) {
        let Some(c) = current_client() else { return };
        let (lock, cv) = &*COALESCER;
        let mut dw = lock.lock().unwrap();
        let rtt = live_rtt_us(&c);
        if rtt > 0 {
            dw.set_rtt_us(rtt);
        }
        if dw.push_relative(dx, dy, Instant::now(), &mut ClientSink(&c)) {
            cv.notify_one();
        }
    }

    fn push_absolute(&self, x: f32, y: f32) {
        let Some(c) = current_client() else { return };
        let (lock, cv) = &*COALESCER;
        let mut dw = lock.lock().unwrap();
        let rtt = live_rtt_us(&c);
        if rtt > 0 {
            dw.set_rtt_us(rtt);
        }
        if dw.push_absolute(x, y, Instant::now(), &mut ClientSink(&c)) {
            cv.notify_one();
        }
    }

    fn flush_and_send_button(&self, held: bool, place: Option<(f32, f32)>, button: Button, down: bool) {
        let Some(c) = current_client() else { return };
        let mut dw = COALESCER.0.lock().unwrap();
        let rtt = live_rtt_us(&c);
        if rtt > 0 {
            dw.set_rtt_us(rtt);
        }
        dw.flush_before_button(held, place, button, down, Instant::now(), &mut ClientSink(&c));
    }

    /// A key's raw HID usage and its mapped usage on the other computer.
    fn usages(&self, code: u32) -> Option<(u16, u16)> {
        let own = remoteman_core::keys::linux_to_hid(code as u16)?;
        let state = STATE.lock().unwrap();
        let mapped = state.target.as_ref().map_or(own, |t| t.input.map(own, &t.os));
        Some((own, mapped))
    }

    /// Whether input goes to the computer now, and whether a point is over the picture (not
    /// under the bar).
    fn forwarding(&self) -> bool {
        let s = STATE.lock().unwrap();
        s.forwarding && s.target.as_ref().is_some_and(|t| t.client.strong_count() > 0)
    }

    fn on_picture(&self, x: f64, y: f64) -> Option<(f32, f32)> {
        let s = STATE.lock().unwrap();
        if !s.forwarding || s.bar.is_some_and(|b| b.holds(x, y)) || !s.picture.holds(x, y) {
            return None;
        }
        let p = s.picture;
        Some((((x as f32 - p.x) / p.width).clamp(0.0, 1.0), ((y as f32 - p.y) / p.height).clamp(0.0, 1.0)))
    }

    /// Let go of every key and mouse button the computer was told is down (the window lost the
    /// keyboard, or the session went).
    fn let_go(&mut self) {
        for usage in std::mem::take(&mut self.held) {
            self.flush_and_send(Event::Key { usage, down: false });
        }
        for button in std::mem::take(&mut self.held_buttons) {
            self.flush_and_send(Event::Button { button, down: false });
        }
        reset_coalescer();
        self.chord = (false, false, false, false);
    }

    /// Hold or free the pointer, and keep or give back the desktop's shortcuts, as the session
    /// and the settings say now.
    fn follow(&mut self) {
        let (session, capture, shortcuts) = {
            let s = STATE.lock().unwrap();
            let live = s.target.as_ref().filter(|t| t.client.strong_count() > 0);
            (live.is_some() && s.forwarding, live.is_some_and(|t| t.input.capture), live.is_some_and(|t| t.shortcuts))
        };
        if !session && self.was_session {
            self.let_go();
            RELEASED.store(false, Ordering::Relaxed);
        }
        self.was_session = session;
        let released = RELEASED.load(Ordering::Relaxed);
        // The pointer: held once it has been in the picture, while capture is chosen.
        let hold = session && capture && !released && self.focused;
        if hold && self.locked.is_none() && self.over {
            if let (Some(c), Some(r), Some(p)) = (&self.constraints, &self.relative_manager, &self.pointer) {
                flush_pointer();
                let lock = c.lock_pointer(&self.window, p, None, zwp_pointer_constraints_v1::Lifetime::Persistent, &self.qh, ());
                let relative = r.get_relative_pointer(p, &self.qh, ());
                self.locked = Some((lock, relative));
                // The other computer draws its pointer in the picture.
                p.set_cursor(self.enter_serial, None, 0, 0);
            }
        } else if !hold && let Some((lock, relative)) = self.locked.take() {
            flush_pointer();
            lock.destroy();
            relative.destroy();
        }
        CAPTURED.store(self.locked.is_some(), Ordering::Relaxed);
        // The desktop's shortcuts (Super, Alt+Tab): the computer's while the window has the keys.
        let inhibit = session && shortcuts && !released && self.focused;
        if inhibit && self.inhibitor.is_none() {
            if let Some(m) = &self.inhibit_manager {
                self.inhibitor = Some(m.inhibit_shortcuts(&self.window, &self.seat, &self.qh, ()));
            }
        } else if !inhibit && let Some(i) = self.inhibitor.take() {
            i.destroy();
        }
        self.wear();
    }

    /// Over the picture, wear the computer's pointer (or none, while it shows none); elsewhere
    /// leave the pointer to GPUI.
    fn wear(&mut self) {
        let want = {
            let s = STATE.lock().unwrap();
            let apart = s.target.as_ref().is_some_and(|t| t.client.strong_count() > 0 && t.input.draw_pointer && !t.input.capture);
            let (x, y) = self.at;
            let on_picture = s.forwarding && !s.bar.is_some_and(|b| b.holds(x, y)) && s.picture.holds(x, y);
            if !apart || !on_picture || !self.over || self.locked.is_some() {
                None
            } else {
                let r = REMOTE.lock().unwrap();
                Some(match &r.shape {
                    Some(c) if r.visible && r.width > 0 && s.picture.width > 0.0 => {
                        // The shape is in the computer's pixels; the picture shows them at this size.
                        let k = s.picture.width / r.width as f32;
                        Wear::Shape { count: r.shape_count, width: ((c.width as f32 * k).round() as i32).max(1), height: ((c.height as f32 * k).round() as i32).max(1) }
                    }
                    _ => Wear::Nothing,
                })
            }
        };
        let Some(want) = want else {
            self.worn = None;
            return;
        };
        let now = Instant::now();
        let changed = self.worn.is_none_or(|(w, _)| w != want);
        // GPUI puts its own (none) on a frame after the pointer comes in or crosses into the
        // picture: put this one on again after it, and now and then while the pointer moves.
        if !changed && self.worn.is_some_and(|(_, at)| now.duration_since(at) < Duration::from_millis(150)) {
            return;
        }
        if changed && std::env::var_os("REMOTEMAN_DEBUG").is_some() {
            eprintln!("input: the pointer wears {want:?}");
        }
        self.put_on(want);
        self.worn = Some((want, now));
        if changed {
            let _ = std::thread::Builder::new().name("pointer".into()).spawn(|| {
                for wait in [60, 200] {
                    std::thread::sleep(Duration::from_millis(wait));
                    wake();
                }
            });
        }
    }

    fn put_on(&mut self, wear: Wear) {
        let Some(pointer) = self.pointer.clone() else { return };
        let Wear::Shape { count, width, height } = wear else {
            pointer.set_cursor(self.enter_serial, None, 0, 0);
            return;
        };
        let (Some(compositor), Some(shm)) = (&self.compositor, &self.shm) else { return };
        let Some(shape) = REMOTE.lock().unwrap().shape.clone() else { return };
        let (surface, viewport) = self.worn_surface.get_or_insert_with(|| {
            let surface = compositor.create_surface(&self.qh, ());
            let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(&surface, &self.qh, ()));
            (surface, viewport)
        });
        // Without wp_viewporter the shape is shown at its own size.
        let (width, height) = if viewport.is_some() { (width, height) } else { (shape.width as i32, shape.height as i32) };
        let hot_x = (shape.hot_x as f32 * width as f32 / shape.width as f32).round() as i32;
        let hot_y = (shape.hot_y as f32 * height as f32 / shape.height as f32).round() as i32;
        let new_shape = self.worn_buffer.as_ref().is_none_or(|(c, _)| *c != count);
        if new_shape || self.worn_size != (width, height, hot_x, hot_y) {
            let mut old = None;
            if new_shape {
                let Some(buffer) = shm_buffer(shm, &self.qh, &shape) else { return };
                surface.attach(Some(&buffer), 0, 0);
                surface.damage_buffer(0, 0, shape.width as i32, shape.height as i32);
                old = self.worn_buffer.replace((count, buffer));
            }
            if let Some(v) = viewport {
                v.set_destination(width, height);
            }
            surface.commit();
            if let Some((_, b)) = old {
                b.destroy();
            }
            self.worn_size = (width, height, hot_x, hot_y);
        }
        pointer.set_cursor(self.enter_serial, Some(surface), hot_x, hot_y);
    }

    /// Ctrl+Alt+Shift with nothing else (checked on raw pre-remapped HID usages): give the
    /// pointer and the shortcuts back, or take them again.
    fn chord(&mut self, own: u16, down: bool) {
        let (ctrl, shift, alt) = (matches!(own, 0xE0 | 0xE4), matches!(own, 0xE1 | 0xE5), matches!(own, 0xE2 | 0xE6));
        let (mut had_ctrl, mut had_alt, mut had_shift, mut spoiled) = self.chord;
        if down {
            had_ctrl |= ctrl;
            had_alt |= alt;
            had_shift |= shift;
            spoiled |= !ctrl && !alt && !shift;
            self.chord = (had_ctrl, had_alt, had_shift, spoiled);
            return;
        }
        if !self.held.is_empty() {
            return;
        }
        self.chord = (false, false, false, false);
        if had_ctrl && had_alt && had_shift && !spoiled {
            RELEASED.fetch_xor(true, Ordering::Relaxed);
        }
    }

    fn spoil_chord(&mut self) {
        if self.chord.0 || self.chord.1 || self.chord.2 {
            self.chord.3 = true;
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Thread {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlSeat, ()> for Thread {
    fn event(me: &mut Self, seat: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event {
            if caps.contains(wl_seat::Capability::Keyboard) {
                if me.keyboard.is_none() {
                    me.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(kb) = me.keyboard.take() {
                if kb.version() >= 3 {
                    kb.release();
                }
                me.focused = false;
                me.let_go();
            }
            if caps.contains(wl_seat::Capability::Pointer) {
                if me.pointer.is_none() {
                    me.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(ptr) = me.pointer.take() {
                if let Some((lock, rel)) = me.locked.take() {
                    lock.destroy();
                    rel.destroy();
                }
                CAPTURED.store(false, Ordering::Relaxed);
                if ptr.version() >= 3 {
                    ptr.release();
                }
                me.over = false;
                me.worn = None;
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Thread {
    fn event(me: &mut Self, _: &WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => me.focused = surface == me.window,
            wl_keyboard::Event::Leave { .. } => {
                me.focused = false;
                me.let_go();
            }
            wl_keyboard::Event::Key { key, state, .. } => {
                let down = matches!(state, WEnum::Value(wl_keyboard::KeyState::Pressed));
                if key == KEY_F11 && !me.held.iter().any(|u| (0xE0..=0xE7).contains(u)) {
                    if down && me.forwarding() {
                        FULLSCREEN_ASKED.store(true, Ordering::Relaxed);
                    }
                    return;
                }
                let Some((own, usage)) = me.usages(key) else { return };
                if down {
                    if !me.focused || !me.forwarding() {
                        return;
                    }
                    me.held.insert(usage);
                    me.flush_and_send(Event::Key { usage, down: true });
                    me.chord(own, true);
                } else if me.held.remove(&usage) {
                    // Only what the computer was told is down.
                    me.flush_and_send(Event::Key { usage, down: false });
                    me.chord(own, false);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for Thread {
    fn event(me: &mut Self, _: &WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } => {
                me.pointer_serial = serial;
                me.enter_serial = serial;
                // Whatever was worn is gone with the pointer's leaving: put it on again.
                me.worn = None;
                me.over = surface == me.window;
                me.at = (surface_x, surface_y);
            }
            wl_pointer::Event::Leave { .. } => {
                if me.locked.is_none() {
                    flush_pointer();
                    reset_coalescer();
                }
                me.over = false;
                me.worn = None;
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                me.at = (surface_x, surface_y);
                // A held pointer says how far it moved instead.
                if me.locked.is_none()
                    && let Some((x, y)) = me.on_picture(surface_x, surface_y)
                {
                    me.push_absolute(x, y);
                }
            }
            wl_pointer::Event::Button { serial, button, state, .. } => {
                me.pointer_serial = serial;
                let down = matches!(state, WEnum::Value(wl_pointer::ButtonState::Pressed));
                let held = me.locked.is_some();
                let place = me.on_picture(me.at.0, me.at.1);
                let button = match button {
                    BTN_LEFT => Button::Left,
                    BTN_RIGHT => Button::Right,
                    BTN_MIDDLE => Button::Middle,
                    BTN_SIDE => Button::Back,
                    BTN_EXTRA => Button::Forward,
                    _ => return,
                };
                if !held && place.is_none() && !(!down && me.held_buttons.contains(&button)) {
                    return;
                }
                me.spoil_chord();
                if down {
                    me.held_buttons.insert(button);
                    me.flush_and_send_button(held, place, button, true);
                } else if me.held_buttons.remove(&button) {
                    me.flush_and_send_button(held, place, button, false);
                }
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => match axis {
                WEnum::Value(wl_pointer::Axis::VerticalScroll) => me.notches.1 += value120,
                WEnum::Value(wl_pointer::Axis::HorizontalScroll) => me.notches.0 += value120,
                _ => {}
            },
            wl_pointer::Event::Axis { axis, value, .. } => match axis {
                WEnum::Value(wl_pointer::Axis::VerticalScroll) => me.pixels.1 += value,
                WEnum::Value(wl_pointer::Axis::HorizontalScroll) => me.pixels.0 += value,
                _ => {}
            },
            wl_pointer::Event::Frame => {
                let (notches, pixels) = (std::mem::take(&mut me.notches), std::mem::take(&mut me.pixels));
                if notches == (0, 0) && pixels == (0.0, 0.0) {
                    return;
                }
                if me.locked.is_none() && me.on_picture(me.at.0, me.at.1).is_none() {
                    return;
                }
                // A wheel's notch is 40 of the computer's pixels, as it always was; a touchpad
                // says its pixels. (A wheel also says pixels: its notches win.)
                let (dx, dy) = if notches != (0, 0) { (notches.0 as f64 / 120.0 * 40.0, notches.1 as f64 / 120.0 * 40.0) } else { pixels };
                let reversed = STATE.lock().unwrap().target.as_ref().is_some_and(|t| t.input.scroll_reversed);
                let k = if reversed { -1.0 } else { 1.0 };
                me.spoil_chord();
                me.flush_and_send(Event::Scroll { dx: (dx * k) as f32, dy: (dy * k) as f32 });
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for Thread {
    fn event(me: &mut Self, _: &ZwpRelativePointerV1, event: zwp_relative_pointer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx_unaccel, dy_unaccel, .. } = event
            && me.forwarding()
        {
            me.push_relative(dx_unaccel as f32, dy_unaccel as f32);
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ()> for Thread {
    fn event(me: &mut Self, _: &ZwpLockedPointerV1, event: zwp_locked_pointer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => {
                CAPTURED.store(true, Ordering::Relaxed);
            }
            zwp_locked_pointer_v1::Event::Unlocked => {
                flush_pointer();
                if let Some((lock, relative)) = me.locked.take() {
                    lock.destroy();
                    relative.destroy();
                }
                CAPTURED.store(false, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for Thread {
    fn event(_: &mut Self, _: &WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(Thread: ignore ZwpPointerConstraintsV1);
delegate_noop!(Thread: ignore WlCompositor);
delegate_noop!(Thread: ignore WlShm);
delegate_noop!(Thread: ignore WlShmPool);
delegate_noop!(Thread: ignore WlBuffer);
delegate_noop!(Thread: ignore WlSurface);
delegate_noop!(Thread: ignore WpViewporter);
delegate_noop!(Thread: ignore WpViewport);
delegate_noop!(Thread: ignore ZwpRelativePointerManagerV1);
delegate_noop!(Thread: ignore ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(Thread: ignore ZwpKeyboardShortcutsInhibitorV1);

/// A buffer holding the computer's pointer: its RGBA (premultiplied) as the BGRA wl_shm takes.
fn shm_buffer(shm: &WlShm, qh: &QueueHandle<Thread>, shape: &CursorShape) -> Option<WlBuffer> {
    use std::io::Write;
    use std::os::fd::{AsFd, FromRawFd, OwnedFd};
    let (width, height) = (shape.width as i32, shape.height as i32);
    let mut pixels = shape.rgba[..(width * height * 4) as usize].to_vec();
    for p in pixels.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    // SAFETY: memfd_create with a NUL-ended name; the descriptor is owned from here.
    let fd = unsafe { libc::memfd_create(c"remoteman-pointer".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    std::fs::File::from(fd.try_clone().ok()?).write_all(&pixels).ok()?;
    let pool = shm.create_pool(fd.as_fd(), pixels.len() as i32, qh, ());
    let buffer = pool.create_buffer(0, width, height, width * 4, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    Some(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Recorded {
        FpsRelative(f32, f32),
        Event(Event),
    }

    #[derive(Default)]
    struct MockSink(Vec<Recorded>);

    impl PointerSink for MockSink {
        fn send_event(&mut self, event: Event) {
            self.0.push(Recorded::Event(event));
        }

        fn send_fps_relative(&mut self, dx: f32, dy: f32) {
            self.0.push(Recorded::FpsRelative(dx, dy));
        }
    }

    #[test]
    fn directwire_routes_fps_flushes_at_zero_us_before_edges_and_polls_trailing() {
        let t0 = Instant::now();
        let mut dw = DirectWireInput::default();
        let mut sink = MockSink::default();

        // WAN 32 ms RTT -> 4 ms coalescing window.
        dw.set_rtt_us(32_000);
        assert!(!dw.push_relative(2.0, -1.0, t0, &mut sink));
        assert_eq!(sink.0, vec![Recorded::FpsRelative(2.0, -1.0)]);

        // High-rate moves inside the 4 ms window coalesce with exact f64 sum.
        assert!(dw.push_relative(1.5, 0.25, t0 + Duration::from_micros(500), &mut sink));
        assert!(dw.push_relative(0.5, 0.75, t0 + Duration::from_micros(1_000), &mut sink));
        assert_eq!(sink.0.len(), 1);

        // Mouse button press flushes buffered FPS relative motion immediately (0 us wait) BEFORE Button!
        dw.flush_before_button(true, None, Button::Left, true, t0 + Duration::from_micros(1_050), &mut sink);
        assert_eq!(
            sink.0,
            vec![
                Recorded::FpsRelative(2.0, -1.0),
                Recorded::FpsRelative(2.0, 1.0),
                Recorded::Event(Event::Button { button: Button::Left, down: true }),
            ]
        );

        // Buffer another relative move, then press a key -> immediate 0 us flush BEFORE Key!
        sink.0.clear();
        assert!(dw.push_relative(-4.0, 3.0, t0 + Duration::from_micros(1_200), &mut sink));
        dw.flush_before_event(Event::Key { usage: 0x1A, down: true }, t0 + Duration::from_micros(1_250), &mut sink);
        assert_eq!(
            sink.0,
            vec![
                Recorded::FpsRelative(-4.0, 3.0),
                Recorded::Event(Event::Key { usage: 0x1A, down: true }),
            ]
        );

        // Trailing move when hand stops flushes on poll_due(deadline).
        sink.0.clear();
        let t_move = t0 + Duration::from_micros(1_500);
        assert!(dw.push_relative(0.75, -0.25, t_move, &mut sink));
        let deadline = dw.next_deadline().expect("trailing move deadline");
        dw.poll_due(deadline - Duration::from_micros(1), &mut sink);
        assert!(sink.0.is_empty());
        dw.poll_due(deadline, &mut sink);
        assert_eq!(sink.0, vec![Recorded::FpsRelative(0.75, -0.25)]);
        assert_eq!(dw.next_deadline(), None);

        // Desktop absolute moves coalesce on WAN and flush immediately before click.
        sink.0.clear();
        let t_abs = deadline + Duration::from_millis(10);
        assert!(!dw.push_absolute(0.2, 0.3, t_abs, &mut sink));
        assert!(dw.push_absolute(0.4, 0.5, t_abs + Duration::from_micros(500), &mut sink));
        dw.flush_before_button(false, Some((0.6, 0.7)), Button::Left, true, t_abs + Duration::from_micros(600), &mut sink);
        assert_eq!(
            sink.0,
            vec![
                Recorded::Event(Event::PointerTo { x: 0.2, y: 0.3 }),
                Recorded::Event(Event::PointerTo { x: 0.6, y: 0.7 }),
                Recorded::Event(Event::Button { button: Button::Left, down: true }),
            ]
        );
    }
}
