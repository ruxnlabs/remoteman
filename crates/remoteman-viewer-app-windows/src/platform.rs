//! The engine (crates/remoteman-viewer-windows, linked as a library) as the window's platform,
//! and what only Windows does with the window: putting it back where it was, maximising and
//! resizing it, and keeping where it is for the next start.

use gpui::{App, Bounds, DisplayId, Window, WindowBounds, px};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remoteman_viewer_app::{J, Notify, Platform, SIZE};
use serde_json::Value;

use crate::Options;
use crate::system::Place;

pub struct Engine {
    words: Vec<String>,
    state: std::path::PathBuf,
    /// Where the window goes: from the command line, or where it was last.
    place: Option<Place>,
    size: (f32, f32),
    hwnd: isize,
}

impl Engine {
    pub fn new(options: &Options) -> Self {
        let size = options.window.unwrap_or(SIZE);
        let place = match options.pos {
            Some(pos) => Some(Place::given(pos, size)),
            None => Place::load(&options.state),
        };
        Self { words: options.engine.clone(), state: options.state.clone(), place, size, hwnd: 0 }
    }
}

fn hwnd_of(window: &Window) -> isize {
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

impl Platform for Engine {
    fn start(&mut self, notify: Notify) -> Result<(), String> {
        remoteman_engine::start(self.words.clone(), Box::new(move || notify())).map_err(|e| format!("{e:#}"))
    }

    fn state(&mut self) -> Option<Value> {
        remoteman_engine::state()
    }

    fn command(&mut self, v: &Value) -> bool {
        remoteman_engine::command(v)
    }

    fn say(&self, line: &str) {
        remoteman_engine::say(line);
    }

    /// On the monitor it was on, put there once the window is made (`shown`).
    fn bounds(&self, cx: &App) -> Option<(Option<DisplayId>, WindowBounds)> {
        let p = self.place?;
        let (left, top, k) = p.monitor();
        let (x, y) = (left as f32 / k, top as f32 / k);
        let display = cx
            .displays()
            .into_iter()
            .min_by(|a, b| {
                let d = |o: gpui::Point<gpui::Pixels>| (f32::from(o.x) - x).powi(2) + (f32::from(o.y) - y).powi(2);
                d(a.bounds().origin).total_cmp(&d(b.bounds().origin))
            })
            .map(|d| d.id());
        Some((display, WindowBounds::Windowed(Bounds::centered(display, gpui::size(px(self.size.0), px(self.size.1)), cx))))
    }

    /// The engine is given the window (sessions are shown in it from now on), and it goes where
    /// it was, or is shown where it is.
    fn shown(&mut self, window: &mut Window) -> Result<(), String> {
        self.hwnd = hwnd_of(window);
        let attached = remoteman_engine::attach(self.hwnd).map_err(|e| format!("{e:#}"));
        match self.place {
            Some(p) => p.apply(self.hwnd),
            None => window.activate_window(),
        }
        let r = self.place.map(|p| format!(" where it was, {:?}{}", (p.rect.left, p.rect.top, p.rect.right - p.rect.left, p.rect.bottom - p.rect.top), if p.maximised { ", maximised" } else { "" }));
        remoteman_engine::say(&format!("window: shown{}", r.unwrap_or_default()));
        attached
    }

    fn close(&mut self, _window: &Window, _cx: &App) -> i32 {
        if let Some(place) = Place::of(self.hwnd) {
            place.save(&self.state);
        }
        remoteman_engine::stop()
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }

    /// Full screen is the engine's own window over the monitor (it hides this one, and shows it
    /// again), and its bar is the engine's.
    fn effect(&mut self, e: &Value, _window: &mut Window) -> bool {
        match e.s("do") {
            "maximise" => crate::system::toggle_maximised(self.hwnd),
            "size" => crate::system::resize_client(self.hwnd, e.n("width"), e.n("height")),
            _ => return false,
        }
        true
    }
}
