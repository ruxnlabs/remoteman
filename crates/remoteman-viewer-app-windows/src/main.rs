//! remoteman for Windows: the app.
//!
//!     remoteman.exe [HOST:PORT] [the engine's words] [--window WxH] [--pos X,Y] [--dark|--light]
//!     remoteman.exe connect ADDRESS:PORT --expect FINGERPRINT --identity CERT.der KEY.der
//!         [--placement extend|main|only|mirror] [--state DIR] [the rest as above]
//!
//! Ordinary people start it with nothing; the rest is for tests, and `connect` for a program
//! that holds a computer's keys itself (Guesthouse): that computer is accepted by its
//! certificate's fingerprint alone, with no pairing, and this PC proves itself with the
//! identity given, the saved one left as it is (the engine's `args.rs`). The engine takes the
//! old program's words (HOST:PORT, --pair, --state, --log, --seconds, --size, --play, ...); these
//! are the view's own: `--window` the window's size in the app's units, `--pos` where it goes in
//! pixels (both instead of where it was last), `--dark` / `--light` the theme (the engine is told
//! too).
//!
//! GPUI with remoteman-ui, in Guesthouse's look, the view only: the window is the viewer's
//! shared one (crates/remoteman-viewer-app), what is on screen is the engine's state, and what
//! people do goes back to the engine as its commands (`platform.rs`). A session is the engine's
//! to show, in a window of its own over this one's client area.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod session_view;
#[cfg(windows)]
mod system;

#[cfg(not(windows))]
fn main() {
    eprintln!("remoteman-app is remoteman for Windows; it runs only there (the Linux viewer is remoteman-viewer)");
    std::process::exit(1);
}

/// What the view takes from the command line; the rest is the engine's.
#[cfg(windows)]
#[derive(Clone)]
pub struct Options {
    pub window: Option<(f32, f32)>,
    pub pos: Option<(i32, i32)>,
    pub theme: remoteman_ui::ThemeFlavor,
    pub engine: Vec<String>,
    /// The state folder (the engine's `--state`, or its default), where the window's place is kept.
    pub state: std::path::PathBuf,
}

#[cfg(windows)]
fn options() -> Options {
    use remoteman_ui::ThemeFlavor;
    let mut o = Options { window: None, pos: None, theme: ThemeFlavor::System, engine: Vec::new(), state: std::path::PathBuf::new() };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--window" => o.window = args.next().and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))),
            "--pos" => o.pos = args.next().and_then(|v| v.split_once(',').and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))),
            "--dark" => {
                o.theme = ThemeFlavor::Dark;
                o.engine.push(a);
            }
            "--light" => {
                o.theme = ThemeFlavor::Light;
                o.engine.push(a);
            }
            _ => o.engine.push(a),
        }
    }
    // Packaged (the Store's MSIX): the state lives in the package's own data folder, which
    // Windows removes with the app, rather than in %APPDATA%.
    if let Some(folder) = system::package_folder().filter(|_| !o.engine.iter().any(|w| w == "--state")) {
        o.engine.push("--state".into());
        o.engine.push(folder.join("remoteman").display().to_string());
    }
    o.state = o
        .engine
        .iter()
        .position(|w| w == "--state")
        .and_then(|i| o.engine.get(i + 1))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("APPDATA").map(std::path::PathBuf::from).unwrap_or_else(|| ".".into()).join("remoteman"));
    o
}

#[cfg(windows)]
fn main() {
    let options = options();
    let packaged = system::package_folder().is_some();
    let engine = Box::new(platform::Engine::new(&options));
    let view = remoteman_viewer_app::Options {
        theme: options.theme,
        window: options.window,
        engine: options.engine.clone(),
        state: options.state.clone(),
        app_id: None,
        session: Some(session_view::render),
    };
    let std::panic::AssertUnwindSafe(run) = std::panic::AssertUnwindSafe(|| remoteman_viewer_app::run(view, engine));
    if let Err(e) = std::panic::catch_unwind(run) {
        let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
        let line = format!("the app ended with an error: {why}");
        remoteman_engine::say(&line);
        // Without --log (as the Start menu starts it), still leave the reason somewhere.
        system::crash_note(&line, packaged);
        std::process::exit(2);
    }
    // Not a return: nothing still running (a stuck decoder, the core's threads) may keep the
    // process alive.
    std::process::exit(remoteman_viewer_app::exit_code());
}
