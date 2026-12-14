//! The Mac host's window, drawn by remoteman-host-ui as on Windows and Linux, inside the Swift
//! host app (apple/Host).
//!
//! The Swift app starts by handing its run loop to GPUI (`rm_host_window_run`); everything it did
//! once the app had launched it does in the callback. It tells the window how to read the host
//! (`rm_host_window_connect`): a snapshot in JSON (`mac::Mac`), and a function that takes what
//! the owner did, in JSON (`mac::tell`). Swift handles that later on the main queue, never inside
//! the call, and says when the host has changed (`rm_host_window_changed`).
//!
//! Also in this library, so that the app links Rust once: the Rust host core (remoteman-core),
//! whose C functions the Swift host calls as before.
#![cfg(target_os = "macos")]

// The core's C functions (rm_host_*) go into the library with the window.
extern crate remoteman_core;

mod mac;
mod window;

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};

use gpui::AsyncApp;
use remoteman_host_ui::Page;

thread_local! {
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
    pub(crate) static BRIDGE: RefCell<Option<Bridge>> = const { RefCell::new(None) };
}

/// Swift's side: the host as JSON (a string from `strdup`, freed here), and what the owner did.
#[derive(Clone, Copy)]
pub(crate) struct Bridge {
    pub snapshot: extern "C" fn() -> *mut c_char,
    pub act: extern "C" fn(*const c_char),
}

/// Runs the app until it quits. `launched` is called, with `context`, once it has started: the
/// app is then GPUI's (an accessory, with no Dock icon), and its delegate is GPUI's too.
#[unsafe(no_mangle)]
pub extern "C" fn rm_host_window_run(launched: extern "C" fn(*mut c_void), context: *mut c_void) {
    let context = context as usize;
    let app = gpui_platform::application().with_quit_mode(gpui::QuitMode::Explicit);
    // Clicking the already-running app in Applications, Spotlight, or Launchpad fires macOS's
    // reopen event; bring the host window forward instead of silently staying in the menu bar.
    app.on_reopen(|cx| {
        if BRIDGE.with(|b| b.borrow().is_some()) {
            window::show(None, cx);
        }
    });
    app.run(move |cx| {
        cx.set_activation_policy(gpui::ActivationPolicy::Accessory);
        APP.with(|app| *app.borrow_mut() = Some(cx.to_async()));
        launched(context as *mut c_void);
    });
}

/// How the window reads the host and tells it what the owner did.
#[unsafe(no_mangle)]
pub extern "C" fn rm_host_window_connect(snapshot: extern "C" fn() -> *mut c_char, act: extern "C" fn(*const c_char)) {
    BRIDGE.with(|b| *b.borrow_mut() = Some(Bridge { snapshot, act }));
}

/// Opens the window, or brings it forward, at `page` ("sharing", "devices", "about"; null or
/// another word leaves the page as it is).
///
/// # Safety
/// `page` is null or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rm_host_window_show(page: *const c_char) {
    let page = if page.is_null() { None } else { unsafe { CStr::from_ptr(page) }.to_str().ok().and_then(Page::from_tag) };
    with_app(move |cx| window::show(page, cx));
}

/// The host has changed: the window is drawn again.
#[unsafe(no_mangle)]
pub extern "C" fn rm_host_window_changed() {
    with_app(window::changed);
}

/// Whether the window is open (and so worth telling of changes).
#[unsafe(no_mangle)]
pub extern "C" fn rm_host_window_open() -> bool {
    window::is_open()
}

/// What the menu-bar menu's first lines say, as the window's status row says it: JSON
/// `{"title": "…", "lines": ["…"]}`. Free it with rm_string_free.
#[unsafe(no_mangle)]
pub extern "C" fn rm_host_window_status() -> *mut c_char {
    let (title, lines) = window::status();
    let text = serde_json::json!({"title": title, "lines": lines}).to_string();
    std::ffi::CString::new(text).map(|c| c.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Runs `f` on the app on the main thread's next turn, never inside the call. Swift may call in
/// while GPUI holds the app: from the launch callback (`rm_host_window_run`'s `launched`), and
/// from anything that callback does, such as opening the window on a start by hand. Updating
/// the app there borrows it twice, and GPUI panics ("RefCell already borrowed").
fn with_app(f: impl FnOnce(&mut gpui::App) + 'static) {
    let Some(app) = APP.with(|a| a.borrow().clone()) else { return };
    let later = app.clone();
    app.foreground_executor().spawn(async move { later.update(f) }).detach();
}
