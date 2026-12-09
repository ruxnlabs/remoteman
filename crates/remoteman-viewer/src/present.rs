//! The picture on a Wayland surface of its own, under the window's as a subsurface, shown from the
//! decoding thread the moment a picture is decoded.
//!
//! GPUI draws the window (the session's bar over the picture) on its surface; the picture is a
//! subsurface below it, desynchronized, so a commit of the picture is shown at the next refresh
//! without waiting for GPUI, and the newest picture wins if two come within one refresh. A black
//! backdrop under the picture fills the window's bars around it. Neither takes input: the pointer
//! and keys stay GPUI's window's.
//!
//! The decoder's DMA-BUF is handed to the compositor as it is: no copy, and a compositor that can
//! put it straight on the display (full screen, a format the display takes) does, which the
//! presentation feedback reports as zero-copy. Each DMA-BUF is made into a `wl_buffer` once
//! (decoders reuse a small pool of surfaces), asynchronously the first time: `create_immed`
//! would make a refusal a protocol error, and that would end GPUI's connection with ours. A
//! picture in memory (a software decoder, or a format the compositor refused) goes in shared
//! memory, converted to RGB.
//!
//! How the picture is timed ("Picture timing"): with vsync, at the next refresh; without, at
//! once, tearing (`wp_tearing_control_v1`, which compositors honour for full-screen windows); and
//! either way the window's content type is "game", so a compositor with variable refresh lets the
//! display follow the pictures.
//!
//! This talks to the compositor on GPUI's own `wl_display`, through a second connection object
//! with an event queue of its own (as `remoteman_ui::blur` does): GPUI goes on reading the socket
//! for both, and what lands on this queue is taken in whenever a picture is shown or the window
//! looks.

use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::color_representation::v1::client::wp_color_representation_manager_v1::{self, WpColorRepresentationManagerV1};
use wayland_protocols::wp::color_representation::v1::client::wp_color_representation_surface_v1::{self, WpColorRepresentationSurfaceV1};
use wayland_protocols::wp::content_type::v1::client::wp_content_type_manager_v1::WpContentTypeManagerV1;
use wayland_protocols::wp::content_type::v1::client::wp_content_type_v1::{self, WpContentTypeV1};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1};
use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{self, Kind, WpPresentationFeedback};
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_manager_v1::WpTearingControlManagerV1;
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1::{self, WpTearingControlV1};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

use crate::decode::{Layout, Picture, Pixels};

/// The window's picture surface, while there is one. The decoding thread shows pictures on it,
/// the window's thread places it.
pub static SCREEN: Mutex<Option<Presenter>> = Mutex::new(None);

/// Show a decoded picture on the window's picture surface, if there is one; else it is given back.
/// A picture that can't be shown as it is sets `in_memory`, which has the decoder hand pictures
/// over in memory from the next one on.
pub fn offer(picture: Picture, arrived: i64, in_memory: &AtomicBool) -> Option<Picture> {
    let mut screen = SCREEN.lock().unwrap();
    let Some(p) = screen.as_mut() else { return Some(picture) };
    if !p.show(picture, arrived) {
        in_memory.store(true, Ordering::Relaxed);
    }
    None
}

/// How pictures are timed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Timing {
    /// At the display's next refresh: the newest picture then.
    #[default]
    Vsync,
    /// At once, where the compositor lets a full-screen window tear.
    Immediate,
}

impl Timing {
    pub fn key(self) -> &'static str {
        match self {
            Timing::Vsync => "vsync",
            Timing::Immediate => "immediate",
        }
    }

    pub fn from_key(key: &str) -> Self {
        if key == "immediate" { Timing::Immediate } else { Timing::Vsync }
    }
}

/// What the presentation feedback has said, for the figures.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shown {
    /// Pictures put on the display, and pictures the compositor dropped for newer ones.
    pub presented: u64,
    pub discarded: u64,
    /// From the picture's arrival here to its being on the display, for the last one, in µs.
    pub latency_us: u64,
    /// The display's refresh, in µHz-free terms: nanoseconds between refreshes (0: not known).
    pub refresh_ns: u32,
    /// The last picture went straight to the display, without the compositor drawing it.
    pub zero_copy: bool,
    /// It was shown with variable refresh (the compositor reports it as not tied to vsync).
    pub vsync: bool,
}

/// Where the picture goes in the window: the session's area, in the window's logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// The ids of the buffers and of feedback, to tie events to them.
#[derive(Default)]
struct State {
    /// Formats and modifiers the compositor takes as DMA-BUFs (linux-dmabuf v3's list).
    formats: HashSet<(u32, u64)>,
    /// Buffers the compositor holds, and what has to live until it lets go of each.
    held: HashMap<ObjectId, Hold>,
    /// Buffers it has let go of since they were last looked at.
    released: Vec<ObjectId>,
    /// The answer to an asynchronous import: the buffer, or nothing if it was refused.
    created: Option<Option<WlBuffer>>,
    /// Each output's refresh in mHz, and the one the picture is on.
    outputs: HashMap<ObjectId, u32>,
    entered: Option<ObjectId>,
    /// Coefficients and ranges the compositor takes (color-representation's list).
    coefficients: HashSet<(u32, u32)>,
    shown: Shown,
    /// The clock presentation times are on (CLOCK_MONOTONIC on every compositor seen).
    clock: u32,
}

enum Hold {
    /// A decoder's surface, kept from being reused while the compositor reads it.
    Frame(#[expect(dead_code, reason = "kept for what dropping it does")] Box<dyn Send>),
    /// A shared-memory buffer, destroyed with its pool when it comes back.
    Shm(WlShmPool),
    /// The backdrop's: kept for good.
    Keep,
}

/// What each DMA-BUF was made into, by the identity of its first plane's file.
struct Imported {
    buffer: WlBuffer,
    /// Its picture's size and format, which a reused file could change.
    key: (u32, u32, u32, u64),
    /// The first plane's file, kept open: while it is, no other DMA-BUF can have its identity,
    /// and the decoder's surface hands out this same one each time.
    _keep: OwnedFd,
}

/// How many DMA-BUFs are kept made into buffers at most (a decoder's pool is a few dozen).
const KEPT_AT_MOST: usize = 48;

pub struct Presenter {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    backdrop: WlSurface,
    backdrop_sub: WlSubsurface,
    backdrop_view: WpViewport,
    compositor: WlCompositor,
    shm: WlShm,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    presentation: Option<WpPresentation>,
    tearing: Option<WpTearingControlV1>,
    representation_manager: Option<WpColorRepresentationManagerV1>,
    /// BT.709, limited range, said of the YUV pictures (and only of them: a compositor ends the
    /// connection over a representation said of an RGB buffer).
    representation: Option<WpColorRepresentationSurfaceV1>,
    /// DMA-BUFs already made into buffers, by (device, inode).
    imported: HashMap<(u64, u64), Imported>,
    /// Formats the compositor refused: their pictures come in memory instead.
    refused: HashSet<(u32, u64)>,
    place: Place,
    /// The size of the picture last shown, for the bars around it.
    picture: (u32, u32),
    shown_any: bool,
    timing: Timing,
    game: Option<bool>,
    /// Kept so that the compositor keeps them.
    _content: Vec<WpContentTypeV1>,
}

// SAFETY: every object here belongs to the connection, which libwayland lets any thread use;
// the presenter is used by one thread at a time (it lives behind a mutex).
unsafe impl Send for Presenter {}

impl Presenter {
    /// A picture's surface under `window`'s, on GPUI's Wayland connection. `None` on X11, or if
    /// the compositor lacks what it needs (subsurfaces, viewporter).
    pub fn new(window: &gpui::Window) -> Option<Self> {
        if gpui::guess_compositor() != "Wayland" {
            return None;
        }
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else { return None };
        let RawWindowHandle::Wayland(parent) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
        // SAFETY: GPUI's `wl_display`, which outlives every window, and so this, which goes with
        // the window. In guest mode the connection isn't closed when this is dropped.
        let backend = unsafe { wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
        let qh = queue.handle();
        // SAFETY: the window's `wl_surface`, GPUI's, valid as long as the window; checked against
        // the interface.
        let parent_id = unsafe { wayland_backend::client::ObjectId::from_ptr(WlSurface::interface(), parent.surface.as_ptr().cast()) }.ok()?;
        let parent = WlSurface::from_id(&connection, parent_id).ok()?;

        let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).ok()?;
        let subcompositor: WlSubcompositor = globals.bind(&qh, 1..=1, ()).ok()?;
        let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ()).ok()?;
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).ok()?;
        // Version 3: the formats come as a list, which the feedback of version 4 replaces.
        let dmabuf: Option<ZwpLinuxDmabufV1> = globals.bind(&qh, 3..=3, ()).ok();
        let presentation: Option<WpPresentation> = globals.bind(&qh, 1..=2, ()).ok();
        let tearing_manager: Option<WpTearingControlManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
        let content_manager: Option<WpContentTypeManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
        let representation_manager: Option<WpColorRepresentationManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
        bind_outputs(&globals, &qh);

        let nothing = compositor.create_region(&qh, ());
        let make = |below: &WlSurface| {
            let surface = compositor.create_surface(&qh, ());
            surface.set_input_region(Some(&nothing));
            let sub = subcompositor.get_subsurface(&surface, &parent, &qh, ());
            sub.set_desync();
            sub.place_below(below);
            let view = viewporter.get_viewport(&surface, &qh, ());
            (surface, sub, view)
        };
        let (surface, subsurface, viewport) = make(&parent);
        let (backdrop, backdrop_sub, backdrop_view) = make(&surface);
        nothing.destroy();

        let tearing = tearing_manager.as_ref().map(|m| m.get_tearing_control(&surface, &qh, ()));
        // A game's content: compositors with variable refresh turn it on for it, and leave the
        // picture alone (no smoothing of its timing).
        let mut content = Vec::new();
        if let Some(m) = &content_manager {
            for s in [&surface, &parent] {
                content.push(m.get_surface_content_type(s, &qh, ()));
            }
        }
        let mut state = State { clock: libc::CLOCK_MONOTONIC as u32, ..State::default() };
        // The formats, the outputs' modes, the coefficients taken.
        queue.roundtrip(&mut state).ok()?;
        if std::env::var_os("REMOTEMAN_DEBUG").is_some() {
            let yuv: Vec<String> = state.formats.iter().filter(|(f, _)| [u32::from_le_bytes(*b"NV12"), u32::from_le_bytes(*b"P010")].contains(f)).map(|(f, m)| format!("{}:{m:#x}", String::from_utf8_lossy(&f.to_le_bytes()))).collect();
            eprintln!("present: {} DMA-BUF formats; YUV ones {yuv:?}; colour coefficients {:?}", state.formats.len(), state.coefficients);
        }
        let mut me = Self {
            connection,
            queue,
            state,
            surface,
            subsurface,
            viewport,
            backdrop,
            backdrop_sub,
            backdrop_view,
            compositor,
            shm,
            dmabuf,
            presentation,
            tearing,
            representation_manager,
            representation: None,
            imported: HashMap::new(),
            refused: HashSet::new(),
            place: Place::default(),
            picture: (0, 0),
            shown_any: false,
            timing: Timing::Vsync,
            game: None,
            _content: content,
        };
        me.backdrop_buffer();
        let _ = me.connection.flush();
        Some(me)
    }

    /// The black under the picture: one pixel, stretched over the session's area.
    fn backdrop_buffer(&mut self) {
        let qh = self.queue.handle();
        let Some(fd) = memfd(4) else { return };
        let pool = self.shm.create_pool(fd.as_fd(), 4, &qh, ());
        let buffer = pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Xrgb8888, &qh, ());
        pool.destroy();
        self.state.held.insert(buffer.id(), Hold::Keep);
        self.backdrop.attach(Some(&buffer), 0, 0);
    }

    pub fn set_timing(&mut self, timing: Timing) {
        if self.timing == timing {
            return;
        }
        self.timing = timing;
        if let Some(t) = &self.tearing {
            t.set_presentation_hint(match timing {
                Timing::Vsync => wp_tearing_control_v1::PresentationHint::Vsync,
                Timing::Immediate => wp_tearing_control_v1::PresentationHint::Async,
            });
        }
    }

    /// Where the session's area is now. Called as GPUI paints the window, so the position (which
    /// GPUI's next commit applies) moves with the window's own picture.
    pub fn place(&mut self, place: Place) {
        if place == self.place {
            return;
        }
        self.place = place;
        if self.shown_any {
            self.lay_out();
            self.surface.commit();
            self.backdrop.commit();
            let _ = self.connection.flush();
        }
    }

    /// Size and place both surfaces for the picture's size: the picture as large as fits, in the
    /// middle, the backdrop under all of the area.
    fn lay_out(&mut self) {
        let p = self.place;
        let whole = |v: f32| v.round().max(1.0) as i32;
        self.backdrop_sub.set_position(whole(p.x), whole(p.y));
        self.backdrop_view.set_destination(whole(p.width), whole(p.height));
        let (pw, ph) = (self.picture.0.max(1) as f32, self.picture.1.max(1) as f32);
        let fit = (p.width / pw).min(p.height / ph);
        let (w, h) = (pw * fit, ph * fit);
        let (x, y) = (p.x + (p.width - w) / 2.0, p.y + (p.height - h) / 2.0);
        self.subsurface.set_position(whole(x), whole(y));
        self.viewport.set_destination(whole(w), whole(h));
        crate::input::STATE.lock().unwrap().picture = crate::input::Rect { x: whole(x) as f32, y: whole(y) as f32, width: whole(w) as f32, height: whole(h) as f32 };
    }

    /// Say how the picture's YUV is to be read (BT.709, limited range, as every host encodes it),
    /// or take that back before an RGB buffer goes on.
    fn say_yuv(&mut self, yuv: bool) {
        if !yuv {
            if let Some(r) = self.representation.take() {
                r.destroy();
            }
            return;
        }
        if self.representation.is_some() {
            return;
        }
        let (bt709, limited) = (wp_color_representation_surface_v1::Coefficients::Bt709 as u32, wp_color_representation_surface_v1::Range::Limited as u32);
        let Some(m) = self.representation_manager.as_ref().filter(|_| self.state.coefficients.contains(&(bt709, limited))) else { return };
        let r = m.get_surface(&self.surface, &self.queue.handle(), ());
        r.set_coefficients_and_range(wp_color_representation_surface_v1::Coefficients::Bt709, wp_color_representation_surface_v1::Range::Limited);
        r.set_chroma_location(wp_color_representation_surface_v1::ChromaLocation::Type0);
        self.representation = Some(r);
    }

    /// Let go of the buffers made of DMA-BUFs the compositor isn't reading now.
    fn forget_imported(&mut self) {
        let held = &self.state.held;
        self.imported.retain(|_, i| {
            let keep = held.contains_key(&i.buffer.id());
            if !keep {
                i.buffer.destroy();
            }
            keep
        });
    }

    /// Whether the window's variable refresh is wanted: the content type says "game", or nothing.
    pub fn set_game(&mut self, game: bool) {
        if self.game == Some(game) {
            return;
        }
        self.game = Some(game);
        for c in &self._content {
            c.set_content_type(if game { wp_content_type_v1::Type::Game } else { wp_content_type_v1::Type::None });
        }
    }

    /// Show nothing (between sessions).
    pub fn hide(&mut self) {
        if !self.shown_any {
            return;
        }
        // The next session's decoder has surfaces of its own.
        self.forget_imported();
        self.refused.clear();
        self.shown_any = false;
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self.backdrop.attach(None, 0, 0);
        self.backdrop.commit();
        // The backdrop's pixel goes back on, for the next time.
        let keep: Vec<ObjectId> = self.state.held.iter().filter(|(_, h)| matches!(h, Hold::Keep)).map(|(id, _)| id.clone()).collect();
        for id in keep {
            if let Ok(b) = WlBuffer::from_id(&self.connection, id) {
                self.backdrop.attach(Some(&b), 0, 0);
            }
        }
        let _ = self.connection.flush();
    }

    /// Take in what the compositor has said: buffers it let go of, presentation times.
    pub fn catch_up(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.state);
        for id in std::mem::take(&mut self.state.released) {
            match self.state.held.remove(&id) {
                // A decoder's surface, its buffer kept for the next time.
                Some(Hold::Frame(_)) | None => {}
                Some(Hold::Shm(pool)) => {
                    pool.destroy();
                    if let Ok(b) = WlBuffer::from_id(&self.connection, id) {
                        b.destroy();
                    }
                }
                Some(Hold::Keep) => {
                    self.state.held.insert(id, Hold::Keep);
                }
            }
        }
    }

    pub fn shown(&mut self) -> Shown {
        self.catch_up();
        self.state.shown
    }

    /// The refresh rate of the display the picture is on, in Hz, as its mode says.
    pub fn refresh(&mut self) -> Option<u32> {
        self.catch_up();
        let mhz = match &self.state.entered {
            Some(id) => self.state.outputs.get(id).copied(),
            None => self.state.outputs.values().copied().max(),
        }?;
        (mhz > 0).then(|| (mhz + 500) / 1000)
    }

    /// Whether a DMA-BUF of this format can be handed over (else the picture should come in memory).
    pub fn takes(&self, fourcc: u32, modifier: u64) -> bool {
        self.dmabuf.is_some() && self.state.formats.contains(&(fourcc, modifier)) && !self.refused.contains(&(fourcc, modifier))
    }

    /// Show a picture now. `arrived`: when its frame came in, in µs on the monotonic clock, for
    /// the latency figure. Returns false if it couldn't be shown as it is (a DMA-BUF the
    /// compositor won't take): the decoder should hand pictures over in memory from now on.
    pub fn show(&mut self, picture: Picture, arrived: i64) -> bool {
        self.catch_up();
        let (width, height) = (picture.width, picture.height);
        let buffer = match picture.pixels {
            Pixels::Dmabuf { fourcc, modifier, planes, hold } => match self.dmabuf_buffer(width, height, fourcc, modifier, &planes) {
                Some(b) => {
                    self.state.held.insert(b.id(), Hold::Frame(hold));
                    self.say_yuv(true);
                    b
                }
                None => return false,
            },
            Pixels::Memory { layout, data, planes } => match self.shm_buffer(width, height, layout, &data, &planes) {
                Some(b) => {
                    self.say_yuv(false);
                    b
                }
                None => return true,
            },
        };
        if self.picture != (width, height) || !self.shown_any {
            self.picture = (width, height);
            self.shown_any = true;
            self.lay_out();
            self.backdrop.commit();
        }
        let qh = self.queue.handle();
        self.surface.attach(Some(&buffer), 0, 0);
        self.viewport.set_source(0.0, 0.0, width as f64, height as f64);
        self.surface.damage_buffer(0, 0, width as i32, height as i32);
        if let Some(p) = &self.presentation {
            p.feedback(&self.surface, &qh, arrived);
        }
        self.surface.commit();
        let _ = self.connection.flush();
        true
    }

    /// The `wl_buffer` for a DMA-BUF: the one made for it before, or a new one, asked for and
    /// waited on (once per surface of the decoder's pool).
    fn dmabuf_buffer(&mut self, width: u32, height: u32, fourcc: u32, modifier: u64, planes: &[(i32, u32, u32)]) -> Option<WlBuffer> {
        if !self.takes(fourcc, modifier) {
            return None;
        }
        let first = planes.first()?.0;
        let identity = identity(first)?;
        let key = (width, height, fourcc, modifier);
        if let Some(known) = self.imported.get(&identity) {
            // Not while the compositor still reads it: a decoder reuses a surface only after
            // the picture in it is let go of, so this would be a stale file.
            if known.key == key && !self.state.held.contains_key(&known.buffer.id()) {
                return Some(known.buffer.clone());
            }
            if let Some(old) = self.imported.remove(&identity) {
                if !self.state.held.contains_key(&old.buffer.id()) {
                    old.buffer.destroy();
                }
            }
        }
        if self.imported.len() >= KEPT_AT_MOST {
            self.forget_imported();
        }
        let dmabuf = self.dmabuf.as_ref()?;
        let qh = self.queue.handle();
        let params = dmabuf.create_params(&qh, ());
        for (i, (fd, offset, stride)) in planes.iter().enumerate() {
            // SAFETY: the decoder's descriptor, open for as long as the picture's hold, which
            // outlives this call.
            let fd = unsafe { BorrowedFd::borrow_raw(*fd) };
            params.add(fd, i as u32, *offset, *stride, (modifier >> 32) as u32, modifier as u32);
        }
        self.state.created = None;
        params.create(width as i32, height as i32, fourcc, zwp_linux_buffer_params_v1::Flags::empty());
        let _ = self.connection.flush();
        // The answer, within a moment: a compositor answers at once.
        let until = std::time::Instant::now() + Duration::from_millis(500);
        while self.state.created.is_none() && std::time::Instant::now() < until {
            if self.queue.blocking_dispatch(&mut self.state).is_err() {
                break;
            }
        }
        params.destroy();
        match self.state.created.take().flatten() {
            Some(buffer) => {
                // SAFETY: the decoder's descriptor, open for this call.
                let keep = unsafe { BorrowedFd::borrow_raw(first) }.try_clone_to_owned().ok()?;
                self.imported.insert(identity, Imported { buffer: buffer.clone(), key, _keep: keep });
                Some(buffer)
            }
            None => {
                eprintln!("remoteman: the compositor didn't take a {}×{} picture of format {:08x}, modifier {modifier:#x}: in memory from now on", width, height, fourcc);
                self.refused.insert((fourcc, modifier));
                None
            }
        }
    }

    /// A picture in memory, converted to RGB in a shared-memory buffer.
    fn shm_buffer(&mut self, width: u32, height: u32, layout: Layout, data: &[u8], planes: &[(usize, usize)]) -> Option<WlBuffer> {
        let stride = width as usize * 4;
        let size = stride * height as usize;
        let fd = memfd(size)?;
        // SAFETY: a fresh file of `size` bytes, mapped for writing and unmapped below.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, std::os::fd::AsRawFd::as_raw_fd(&fd), 0) };
        if map == libc::MAP_FAILED {
            return None;
        }
        // SAFETY: the mapping just made, `size` bytes.
        let out = unsafe { std::slice::from_raw_parts_mut(map.cast::<u8>(), size) };
        to_rgb(width as usize, height as usize, layout, data, planes, out);
        // SAFETY: the mapping made above.
        unsafe { libc::munmap(map, size) };
        let qh = self.queue.handle();
        let pool = self.shm.create_pool(fd.as_fd(), size as i32, &qh, ());
        let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, wl_shm::Format::Xrgb8888, &qh, ());
        self.state.held.insert(buffer.id(), Hold::Shm(pool));
        Some(buffer)
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        for (_, i) in self.imported.drain() {
            i.buffer.destroy();
        }
        self.subsurface.destroy();
        self.surface.destroy();
        self.backdrop_sub.destroy();
        self.backdrop.destroy();
        let _ = self.connection.flush();
        let _ = &self.compositor;
    }
}

fn bind_outputs(globals: &GlobalList, qh: &QueueHandle<State>) {
    globals.contents().with_list(|list| {
        for g in list.iter().filter(|g| g.interface == WlOutput::interface().name) {
            let _: WlOutput = globals.registry().bind(g.name, g.version.min(4), qh, ());
        }
    });
}

/// A file in memory of `size` bytes, for a shared-memory pool.
fn memfd(size: usize) -> Option<OwnedFd> {
    // SAFETY: memfd_create with a constant name; the descriptor is owned below.
    let fd = unsafe { libc::memfd_create(c"remoteman-picture".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    // SAFETY: a descriptor just made, owned by nothing else.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: a valid descriptor.
    (unsafe { libc::ftruncate(std::os::fd::AsRawFd::as_raw_fd(&fd), size as libc::off_t) } == 0).then_some(fd)
}

/// The identity of a DMA-BUF's file: one per buffer, whichever descriptor names it.
fn identity(fd: i32) -> Option<(u64, u64)> {
    // SAFETY: fstat on a descriptor, into a zeroed structure.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    (unsafe { libc::fstat(fd, &mut st) } == 0).then_some((st.st_dev, st.st_ino))
}

/// BT.709, limited range, to 8-bit RGB (XRGB8888 in memory order: B, G, R, X).
fn to_rgb(width: usize, height: usize, layout: Layout, data: &[u8], planes: &[(usize, usize)], out: &mut [u8]) {
    // Every sample as 8 bits.
    let sample = |plane: usize, x: usize, y: usize, wide: bool| -> i32 {
        let (start, pitch) = planes[plane];
        if wide {
            let at = start + y * pitch + x * 2;
            let v = u16::from_le_bytes([data[at], data[at + 1]]);
            match layout {
                Layout::Yuv444Low10 => (v >> 2) as i32,
                _ => (v >> 8) as i32,
            }
        } else {
            data[start + y * pitch + x] as i32
        }
    };
    let wide = !matches!(layout, Layout::Nv12);
    for y in 0..height {
        for x in 0..width {
            let (luma, cb, cr) = match layout {
                Layout::Nv12 | Layout::P010 => {
                    let (cx, cy) = (x / 2 * 2, y / 2);
                    let step = if wide { 1 } else { 0 };
                    let _ = step;
                    (sample(0, x, y, wide), sample(1, cx, cy, wide), sample(1, cx + 1, cy, wide))
                }
                Layout::Yuv444High16 | Layout::Yuv444Low10 => (sample(0, x, y, true), sample(1, x, y, true), sample(2, x, y, true)),
            };
            let c = (luma - 16) * 298;
            let (d, e) = (cb - 128, cr - 128);
            let clamp = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
            let at = (y * width + x) * 4;
            out[at] = clamp(c + 541 * d);
            out[at + 1] = clamp(c - 55 * d - 136 * e);
            out[at + 2] = clamp(c + 459 * e);
            out[at + 3] = 255;
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for State {
    fn event(state: &mut Self, _: &ZwpLinuxDmabufV1, event: zwp_linux_dmabuf_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwp_linux_dmabuf_v1::Event::Modifier { format, modifier_hi, modifier_lo } = event {
            state.formats.insert((format, (modifier_hi as u64) << 32 | modifier_lo as u64));
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for State {
    fn event(state: &mut Self, _: &ZwpLinuxBufferParamsV1, event: zwp_linux_buffer_params_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => state.created = Some(Some(buffer)),
            zwp_linux_buffer_params_v1::Event::Failed => state.created = Some(None),
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(state: &mut Self, buffer: &WlBuffer, event: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = event {
            state.released.push(buffer.id());
        }
    }
}

impl Dispatch<WlSurface, ()> for State {
    fn event(state: &mut Self, _: &WlSurface, event: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_surface::Event::Enter { output } => state.entered = Some(output.id()),
            wl_surface::Event::Leave { output } if state.entered.as_ref() == Some(&output.id()) => state.entered = None,
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(state: &mut Self, output: &WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Mode { flags: WEnum::Value(flags), refresh, .. } = event
            && flags.contains(wl_output::Mode::Current)
        {
            state.outputs.insert(output.id(), refresh.max(0) as u32);
        }
    }
}

impl Dispatch<WpPresentation, ()> for State {
    fn event(state: &mut Self, _: &WpPresentation, event: wp_presentation::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock = clk_id;
        }
    }
}

impl Dispatch<WpPresentationFeedback, i64> for State {
    fn event(state: &mut Self, _: &WpPresentationFeedback, event: wp_presentation_feedback::Event, arrived: &i64, _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, flags, .. } => {
                let s = &mut state.shown;
                s.presented += 1;
                s.refresh_ns = refresh;
                if let WEnum::Value(flags) = flags {
                    s.zero_copy = flags.contains(Kind::ZeroCopy);
                    s.vsync = flags.contains(Kind::Vsync);
                }
                let at = ((tv_sec_hi as i64) << 32 | tv_sec_lo as i64) * 1_000_000 + tv_nsec as i64 / 1000;
                if state.clock == libc::CLOCK_MONOTONIC as u32 && *arrived > 0 {
                    s.latency_us = (at - *arrived).max(0) as u64;
                }
            }
            wp_presentation_feedback::Event::Discarded => state.shown.discarded += 1,
            _ => {}
        }
    }
}

impl Dispatch<WpColorRepresentationManagerV1, ()> for State {
    fn event(state: &mut Self, _: &WpColorRepresentationManagerV1, event: wp_color_representation_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_color_representation_manager_v1::Event::SupportedCoefficientsAndRanges { coefficients: WEnum::Value(c), range: WEnum::Value(r) } = event {
            state.coefficients.insert((c as u32, r as u32));
        }
    }
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlSubcompositor);
delegate_noop!(State: ignore WlSubsurface);
delegate_noop!(State: ignore WlRegion);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WpViewporter);
delegate_noop!(State: ignore WpViewport);
delegate_noop!(State: ignore WpTearingControlManagerV1);
delegate_noop!(State: ignore WpTearingControlV1);
delegate_noop!(State: ignore WpContentTypeManagerV1);
delegate_noop!(State: ignore WpContentTypeV1);
delegate_noop!(State: ignore WpColorRepresentationSurfaceV1);
