//! The Mac viewer's GPUI window, drawn by `remoteman-viewer-app` as on Windows and Linux, inside
//! the Swift viewer app (`apple/Mac`).
//!
//! Swift hands the AppKit run loop to GPUI via `rm_viewer_window_run`, supplies JSON state via
//! `snapshot`, and receives JSON commands via `act` (handled asynchronously on the main queue).
//! During a streaming session GPUI's window becomes transparent over `ViewerView`'s Metal surface
//! and draws the floating session pill, menus, figures, transfers, and dialogs on top.
//!
//! Also in this library so the app links Rust once: `remoteman-core`, whose C functions the Swift
//! viewer calls as before.
#![cfg(target_os = "macos")]

extern crate remoteman_core;

mod session_view;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use gpui::{
    App, AsyncApp, DisplayId, Image, ImageFormat, KeyBinding, Menu, MenuItem, Window, WindowBounds, WindowHandle, actions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remoteman_ui::window_placement::SavedWindowBounds;
use remoteman_ui::{ThemeFlavor, text_input};
use remoteman_viewer_app::{J, Notify, Options, Platform, Viewer, cmd, open_viewer_window};
use serde_json::{Value, json};

unsafe extern "C" {
    fn free(p: *mut c_void);
}

#[derive(Clone, Copy)]
struct Callbacks {
    on_shown: extern "C" fn(*mut c_void),
    snapshot: extern "C" fn() -> *mut c_char,
    act: extern "C" fn(*const c_char),
    on_close: extern "C" fn() -> c_int,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RectF64 {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct OverlayState {
    /// True while a live streaming video surface is visible under GPUI.
    pub session: bool,
    /// True while a GPUI menu, dialog, waiting screen, or report must capture all mouse events.
    pub captures_all: bool,
    /// True while GPUI draws any visible UI over the video surface (pill, figures, menus, notices).
    pub visible_ui: bool,
    /// Window-local top-left-origin bounds of the floating interactive pill (None when hidden).
    pub pill: Option<RectF64>,
}

static NOTIFY: Mutex<Option<Notify>> = Mutex::new(None);

thread_local! {
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<WindowHandle<Viewer>>> = const { RefCell::new(None) };
    static OVERLAY: Cell<OverlayState> = const { Cell::new(OverlayState { session: false, captures_all: true, visible_ui: true, pill: None }) };
    static HOVER_NEAR: Cell<bool> = const { Cell::new(false) };
    static HOVER_DIRTY: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn set_overlay(state: OverlayState) {
    OVERLAY.with(|o| o.set(state));
}

pub(crate) fn set_overlay_pill(rect: Option<RectF64>) {
    OVERLAY.with(|o| {
        let mut s = o.get();
        s.pill = rect;
        o.set(s);
    });
}

pub(crate) fn hover_near() -> bool {
    HOVER_NEAR.with(|h| h.get())
}

pub(crate) fn set_hover_local(near: bool) {
    let changed = HOVER_NEAR.with(|h| {
        let prev = h.get();
        h.set(near);
        prev != near
    });
    if changed {
        HOVER_DIRTY.with(|d| d.set(true));
        trigger_notify();
    }
}

fn trigger_notify() {
    if let Ok(guard) = NOTIFY.lock()
        && let Some(notify) = guard.as_ref()
    {
        notify();
    }
}

fn take_c_string(raw: *mut c_char) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
    unsafe { free(raw.cast()) };
    Some(text)
}

actions!(
    remoteman_mac_viewer,
    [About, CheckUpdates, OpenSettings, HideApp, CloseWindow, QuitApp]
);

#[derive(Clone, PartialEq, Eq)]
struct ThumbKey {
    path: String,
    len: u64,
    mtime_ns: u128,
}

struct CachedThumb {
    key: ThumbKey,
    image: Arc<Image>,
}

#[derive(Default)]
struct Thumbnails {
    current: HashMap<String, CachedThumb>,
    retired: Vec<Arc<Image>>,
}

impl Thumbnails {
    fn update(&mut self, state: &Value) {
        let mut previous = std::mem::take(&mut self.current);
        for computer in state.a("computers") {
            let id = computer.s("id");
            let path = computer.s("thumbnail");
            if id.is_empty() || path.is_empty() {
                continue;
            }
            let Ok(meta) = std::fs::metadata(path) else { continue };
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let key = ThumbKey { path: path.to_owned(), len: meta.len(), mtime_ns };
            if let Some(prior) = previous.remove(id) {
                if prior.key == key {
                    self.current.insert(id.to_owned(), prior);
                    continue;
                }
                self.retired.push(prior.image);
            }
            if let Ok(bytes) = std::fs::read(path) {
                let image = Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes));
                self.current.insert(id.to_owned(), CachedThumb { key, image });
            }
        }
        self.retired.extend(previous.into_values().map(|t| t.image));
    }

    fn get(&self, id: &str) -> Option<Arc<Image>> {
        self.current.get(id).map(|t| t.image.clone())
    }

    fn evict(&mut self, cx: &mut App) {
        for image in self.retired.drain(..) {
            if !self.current.values().any(|t| t.image.id() == image.id()) {
                image.remove_asset(cx);
            }
        }
    }
}

fn mac_state_dir() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--state"
            && let Some(value) = args.next()
        {
            let path = PathBuf::from(&value);
            return if path.is_absolute() {
                path
            } else {
                std::env::current_dir().unwrap_or_default().join(path)
            };
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/remoteman")
}

struct MacPlatform {
    callbacks: Callbacks,
    thumbnails: Thumbnails,
    state_dir: PathBuf,
    persist_bounds: bool,
    last_saved_bounds: Option<SavedWindowBounds>,
    pending_bounds: Option<(SavedWindowBounds, Instant)>,
}

impl MacPlatform {
    fn new(callbacks: Callbacks, persist_bounds: bool) -> Self {
        let state_dir = mac_state_dir();
        let last_saved_bounds = if persist_bounds { SavedWindowBounds::load(&state_dir) } else { None };
        Self {
            callbacks,
            thumbnails: Thumbnails::default(),
            state_dir,
            persist_bounds,
            last_saved_bounds,
            pending_bounds: None,
        }
    }

    fn send_action(&self, v: &Value) -> bool {
        let Ok(cstr) = CString::new(v.to_string()) else { return false };
        (self.callbacks.act)(cstr.as_ptr());
        true
    }
}

fn dispatch_to_window(cx: &mut App, command: Value) {
    let handle = WINDOW.with(|w| *w.borrow());
    if let Some(handle) = handle {
        let _ = handle.update(cx, |viewer, window, cx| {
            viewer.command(&command, window, cx);
        });
    }
}

impl Platform for MacPlatform {
    fn init(&mut self, cx: &mut App) {
        cx.on_action(|_: &About, cx| {
            cx.defer(|cx| dispatch_to_window(cx, cmd("about", Value::Null)));
        });
        cx.on_action(|_: &CheckUpdates, cx| {
            cx.defer(|cx| dispatch_to_window(cx, cmd("update-check-menu", Value::Null)));
        });
        cx.on_action(|_: &OpenSettings, cx| {
            cx.defer(|cx| dispatch_to_window(cx, cmd("settings", Value::Null)));
        });
        cx.on_action(|_: &HideApp, cx| cx.hide());
        cx.on_action(|_: &CloseWindow, cx| {
            let handle = WINDOW.with(|w| *w.borrow());
            if let Some(handle) = handle {
                let _ = handle.update(cx, |v, window, cx| v.close(window, cx));
            }
            cx.quit();
        });
        cx.on_action(|_: &QuitApp, cx| {
            let handle = WINDOW.with(|w| *w.borrow());
            if let Some(handle) = handle {
                let _ = handle.update(cx, |v, window, cx| v.close(window, cx));
            }
            cx.quit();
        });
        cx.bind_keys([
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-h", HideApp, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
            KeyBinding::new("cmd-q", QuitApp, None),
        ]);
        cx.set_menus(vec![
            Menu {
                name: "remoteman".into(),
                items: vec![
                    MenuItem::action("About remoteman", About),
                    MenuItem::action("Check for Updates…", CheckUpdates),
                    MenuItem::separator(),
                    MenuItem::action("Settings…", OpenSettings),
                    MenuItem::separator(),
                    MenuItem::action("Hide remoteman", HideApp),
                    MenuItem::separator(),
                    MenuItem::action("Quit remoteman", QuitApp),
                ],
                disabled: false,
            },
            Menu {
                name: "Edit".into(),
                items: vec![
                    MenuItem::os_action("Cut", text_input::Cut, gpui::OsAction::Cut),
                    MenuItem::os_action("Copy", text_input::Copy, gpui::OsAction::Copy),
                    MenuItem::os_action("Paste", text_input::Paste, gpui::OsAction::Paste),
                    MenuItem::os_action("Select All", text_input::SelectAll, gpui::OsAction::SelectAll),
                ],
                disabled: false,
            },
            Menu {
                name: "Window".into(),
                items: vec![MenuItem::action("Close Window", CloseWindow)],
                disabled: false,
            },
        ]);
    }

    fn start(&mut self, notify: Notify) -> Result<(), String> {
        if let Ok(mut guard) = NOTIFY.lock() {
            *guard = Some(notify);
        }
        Ok(())
    }

    fn state(&mut self) -> Option<Value> {
        let raw = (self.callbacks.snapshot)();
        let text = take_c_string(raw)?;
        let value: Value = serde_json::from_str(&text).ok()?;
        let kind = value.o("screen").s("kind");
        if kind != "session" {
            set_overlay(OverlayState { session: false, captures_all: true, visible_ui: true, pill: None });
            HOVER_NEAR.with(|h| h.set(false));
            self.thumbnails.update(&value);
        }
        Some(value)
    }

    fn thumbnail(&self, id: &str) -> Option<Arc<Image>> {
        self.thumbnails.get(id)
    }

    fn command(&mut self, v: &Value) -> bool {
        self.send_action(v)
    }

    fn say(&self, _line: &str) {}

    fn bounds(&self, cx: &App) -> Option<(Option<DisplayId>, WindowBounds)> {
        if !self.persist_bounds {
            return None;
        }
        SavedWindowBounds::load(&self.state_dir).and_then(|b| b.resolve(cx, (720.0, 520.0)))
    }

    fn shown(&mut self, window: &mut Window) -> Result<(), String> {
        let handle = window.window_handle().map_err(|e| e.to_string())?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err("AppKit window handle expected".into());
        };
        window.set_window_title("remoteman");
        (self.callbacks.on_shown)(appkit.ns_view.as_ptr());
        Ok(())
    }

    fn close(&mut self, window: &Window, cx: &App) -> i32 {
        if self.persist_bounds
            && let Some(bounds) = SavedWindowBounds::from_window(window, cx)
            && self.last_saved_bounds.as_ref() != Some(&bounds)
        {
            bounds.save(&self.state_dir);
            self.last_saved_bounds = Some(bounds);
            self.pending_bounds = None;
        }
        WINDOW.with(|w| *w.borrow_mut() = None);
        set_overlay(OverlayState { session: false, captures_all: true, visible_ui: true, pill: None });
        (self.callbacks.on_close)()
    }

    fn effect(&mut self, e: &Value, window: &mut Window) -> bool {
        match e.s("do") {
            "fullscreen" => {
                window.toggle_fullscreen();
                true
            }
            "activate" => {
                window.activate_window();
                true
            }
            _ => false,
        }
    }

    fn tick_interval(&self) -> Duration {
        Duration::from_millis(16)
    }

    fn tick(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if self.persist_bounds && !window.is_fullscreen()
            && let Some(bounds) = SavedWindowBounds::from_window(window, cx)
        {
            if self.last_saved_bounds.as_ref() != Some(&bounds) {
                let now = Instant::now();
                match &self.pending_bounds {
                    Some((pending, since)) if *pending == bounds => {
                        if now.duration_since(*since) >= Duration::from_millis(500) {
                            bounds.save(&self.state_dir);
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
        self.thumbnails.evict(cx);
        HOVER_DIRTY.with(|d| d.replace(false))
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Runs the GPUI viewer application until it quits.
#[unsafe(no_mangle)]
pub extern "C" fn rm_viewer_window_run(
    width: f32,
    height: f32,
    launched: extern "C" fn(*mut c_void),
    context: *mut c_void,
    on_shown: extern "C" fn(*mut c_void),
    snapshot: extern "C" fn() -> *mut c_char,
    act: extern "C" fn(*const c_char),
    on_close: extern "C" fn() -> c_int,
) {
    let context = context as usize;
    let callbacks = Callbacks { on_shown, snapshot, act, on_close };
    gpui_platform::application().run(move |cx| {
        cx.set_activation_policy(gpui::ActivationPolicy::Regular);
        text_input::bind_keys(cx);
        APP.with(|a| *a.borrow_mut() = Some(cx.to_async()));
        launched(context as *mut c_void);

        let explicit_window = (width > 0.0 && height > 0.0).then_some((width, height));
        let mut platform: Box<dyn Platform> = Box::new(MacPlatform::new(callbacks, explicit_window.is_none()));
        platform.init(cx);
        let options = Options {
            theme: ThemeFlavor::System,
            window: explicit_window,
            engine: Vec::new(),
            state: PathBuf::new(),
            app_id: None,
            session: Some(session_view::render),
        };
        let opened = open_viewer_window(options, platform, cx, |v, window, cx| {
            v.close(window, cx);
            cx.quit();
            true
        });
        cx.spawn(async move |cx| match opened.await {
            Ok(handle) => {
                WINDOW.with(|w| *w.borrow_mut() = Some(handle));
                cx.update(|cx| {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                    cx.activate(true);
                });
            }
            Err(e) => {
                eprintln!("remoteman: the window can't be opened: {e}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

/// Marks the viewer state as changed so GPUI refreshes on the next tick.
#[unsafe(no_mangle)]
pub extern "C" fn rm_viewer_window_changed() {
    trigger_notify();
}

/// Updates whether the pointer is at the top edge / floating session pill.
#[unsafe(no_mangle)]
pub extern "C" fn rm_viewer_window_set_hover(near: bool) {
    set_hover_local(near);
}

/// Reports the current session overlay state for AppKit `hitTest:` and `resetCursorRects`.
///
/// # Safety
/// Non-null output pointers must be valid for writes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_viewer_window_overlay_state(
    session: *mut bool,
    captures_all: *mut bool,
    pill_x: *mut f64,
    pill_y: *mut f64,
    pill_w: *mut f64,
    pill_h: *mut f64,
) {
    let s = OVERLAY.with(|o| o.get());
    unsafe {
        if !session.is_null() {
            *session = s.session;
        }
        if !captures_all.is_null() {
            *captures_all = s.captures_all;
        }
        let r = s.pill.unwrap_or_default();
        if !pill_x.is_null() {
            *pill_x = r.x;
        }
        if !pill_y.is_null() {
            *pill_y = r.y;
        }
        if !pill_w.is_null() {
            *pill_w = r.w;
        }
        if !pill_h.is_null() {
            *pill_h = r.h;
        }
    }
}

/// True while GPUI draws any visible overlay above the video layer.
#[unsafe(no_mangle)]
pub extern "C" fn rm_viewer_window_overlay_visible() -> bool {
    OVERLAY.with(|o| o.get().visible_ui)
}

/// Requests that the GPUI application quit cleanly.
#[unsafe(no_mangle)]
pub extern "C" fn rm_viewer_window_quit() {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        app.update(|cx| {
            let handle = WINDOW.with(|w| *w.borrow());
            if let Some(handle) = handle {
                let _ = handle.update(cx, |v, window, cx| v.close(window, cx));
            }
            cx.quit();
        });
    }
}

pub(crate) fn close_window_cmd() -> Value {
    cmd("disconnect", json!({}))
}
