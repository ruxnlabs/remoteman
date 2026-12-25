//! The one window: Guesthouse's unified 52px title bar, the active page, a floating bottom switcher
//! on a computer's pages, its dialogs, and a line of news. The engine is the platform's ([`Platform`]);
//! state changes mark a flag read on the next 16 ms tick.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, DisplayId, Entity, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, Styled, TitlebarOptions,
    Window, WindowBounds, WindowOptions, div, px,
};
use remoteman_ui::text_input::{self, TextInput};
use remoteman_ui::{BackdropMode, Palette, ThemeFlavor, drive, shell, window_placement};
use serde_json::{Value, json};

/// What the process ends with, set when the window closes and the engine stops.
static CODE: AtomicI32 = AtomicI32::new(0);

pub fn exit_code() -> i32 {
    CODE.load(Ordering::Relaxed)
}

/// The window's size the first time (in the app's units), and its least.
pub const SIZE: (f32, f32) = (1180.0, 760.0);
const MIN_SIZE: (f32, f32) = (720.0, 520.0);

const LAUNCHER_BACKDROP: BackdropMode = BackdropMode::FrostedGlass;

/// Says the engine's state has changed. It may be called on any thread.
pub type Notify = Box<dyn Fn() + Send + Sync>;

/// The engine, and what only the platform can do with the window. Every call comes on the
/// window's thread.
pub trait Platform: 'static {
    /// Installs platform menus and application actions.
    fn init(&mut self, _cx: &mut App) {}
    /// Starts the engine.
    fn start(&mut self, notify: Notify) -> Result<(), String>;
    /// The whole state, if there is one to read.
    fn state(&mut self) -> Option<Value>;
    /// Whether this window is the launcher, which draws its own titlebar; a Mac's session window
    /// keeps the system's.
    fn launcher(&self) -> bool { true }
    /// Current discovery status for the persistent macOS sidebar, including during settings.
    #[cfg(target_os = "macos")]
    fn discovery(&self) -> Option<&str> { None }
    /// A platform page displayed in place of the launcher or session.
    fn foreground_page(&mut self, _window: &mut Window, _cx: &mut Context<Viewer>) -> Option<AnyElement> {
        None
    }
    /// The saved picture for a computer's launcher card, when the platform provides one.
    fn thumbnail(&self, _id: &str) -> Option<std::sync::Arc<gpui::Image>> {
        None
    }
    /// What people did; false if the engine didn't take it.
    fn command(&mut self, v: &Value) -> bool;
    /// A line for the log.
    fn say(&self, line: &str);
    /// Where the window opens: a monitor, and its bounds there. None: centred on the monitor
    /// under the pointer.
    fn bounds(&self, _cx: &App) -> Option<(Option<DisplayId>, WindowBounds)> {
        None
    }
    /// The window is made: the engine is given it, and it goes where it was.
    fn shown(&mut self, window: &mut Window) -> Result<(), String>;
    /// The window closes: where it is is kept, and the engine stops. The process's exit code.
    fn close(&mut self, window: &Window, cx: &App) -> i32;
    /// What only the platform does with the window (`maximise`, `size`, full screen); false if
    /// it isn't the platform's.
    fn effect(&mut self, _e: &Value, _window: &mut Window) -> bool {
        false
    }
    /// How often to poll for engine changes on this platform.
    fn tick_interval(&self) -> Duration { Duration::from_millis(16) }
    /// On the window's thread, for an engine that works there; true if the state
    /// has changed.
    fn tick(&mut self, _window: &mut Window, _cx: &mut App) -> bool {
        false
    }
    /// The engine itself, for the platform's own session layer.
    fn as_any(&mut self) -> &mut dyn std::any::Any;
}

/// What draws the session's layer, where the view does (Linux).
pub type SessionView = fn(&mut Viewer, &mut Window, &mut Context<Viewer>) -> AnyElement;

pub struct Options {
    pub theme: ThemeFlavor,
    /// The window's size the first time, in the app's units.
    pub window: Option<(f32, f32)>,
    /// The engine's words, for the walk file (`--ui`).
    pub engine: Vec<String>,
    /// The state folder.
    pub state: PathBuf,
    /// The launcher entry's name (Linux), which the desktop takes the window's icon from; none
    /// on Windows.
    pub app_id: Option<&'static str>,
    pub session: Option<SessionView>,
}

/// The state's fields, with nothing where a field is missing or of another kind.
pub trait J {
    fn o(&self, key: &str) -> &Value;
    fn s(&self, key: &str) -> &str;
    fn b(&self, key: &str) -> bool;
    fn n(&self, key: &str) -> f64;
    fn a(&self, key: &str) -> &[Value];
}

static NULL: Value = Value::Null;

impl J for Value {
    fn o(&self, key: &str) -> &Value { self.get(key).unwrap_or(&NULL) }
    fn s(&self, key: &str) -> &str { self.get(key).and_then(Value::as_str).unwrap_or("") }
    fn b(&self, key: &str) -> bool { self.get(key).and_then(Value::as_bool).unwrap_or(false) }
    fn n(&self, key: &str) -> f64 { self.get(key).and_then(Value::as_f64).unwrap_or(0.0) }
    fn a(&self, key: &str) -> &[Value] { self.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) }
}

static GERMAN: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
pub fn set_german(german: bool) {
    GERMAN.store(german, Ordering::Relaxed);
}

pub fn uses_german() -> bool {
    GERMAN.load(Ordering::Relaxed)
}

/// Text of a shared control in the viewer's selected language.
pub fn label<'a>(english: &'a str, german: &'a str) -> &'a str {
    if uses_german() { german } else { english }
}

pub fn pc(words: &str) -> String {
    if cfg!(windows) {
        return words.to_owned();
    }
    let words = words.replace("this PC", "this device").replace("This PC", "This device").replace("Windows key", "Super key");
    let others = if cfg!(target_os = "macos") { "Pair a Windows PC, a Linux PC or another Mac" } else { "Pair a Windows PC, a Mac or another Linux computer" };
    words.replace("Pair a Linux PC, a Mac or another Windows PC", others)
}

/// An engine command: `{"do": what, ...more}`.
pub fn cmd(what: &str, more: Value) -> Value {
    let mut v = if more.is_object() { more } else { Value::Object(Default::default()) };
    v["do"] = Value::String(what.into());
    v
}

pub struct Viewer {
    /// Why the engine didn't start, if it didn't.
    pub failed: Option<String>,
    pub state: Value,
    pub(crate) selected: String,
    /// Computer currently shown in the focused Overview page (or whose Settings tab is open).
    pub(crate) viewing_computer: Option<String>,
    /// Active filter on the All Computers grid.
    pub(crate) filter: crate::overview::ComputerFilter,
    pub platform: Box<dyn Platform>,
    flavor: ThemeFlavor,
    /// The theme the app was started with (`--theme`): it stands over the one in the settings.
    asked: ThemeFlavor,
    accent: remoteman_ui::AccentColor,
    backdrop: BackdropMode,
    pub palette: Palette,
    /// The engine said something has changed.
    pending: Arc<AtomicBool>,
    /// The menu or drop-down that is open, by its id.
    pub open_menu: Option<String>,
    /// What is being typed: the pair dialog's address, the edit dialog's, the locked page's
    /// password (and the second factor's code), a computer's new name. And "Remember it".
    pub pair_input: Entity<TextInput>,
    #[cfg(target_os = "macos")]
    pub pair_name_input: Entity<TextInput>,
    pub address_input: Entity<TextInput>,
    pub password_input: Entity<TextInput>,
    pub name_input: Entity<TextInput>,
    pub relay: crate::relay_ui::RelayInputs,
    pub remember: Option<bool>,
    /// The computer the name being typed is for, and how many times it was typed into (a rename
    /// goes to the engine when the typing has stopped for a moment).
    name_for: String,
    name_typed: u64,
    /// The dialog shown, as `dialogs::key` has it.
    dialog_key: String,
    /// A line of news that was closed.
    toast_closed: Option<String>,
    /// For tests: a file whose words are the next walk step for the engine, and the last one.
    walk: Option<(PathBuf, String)>,
    focus: FocusHandle,
    closing: bool,
    session_view: Option<SessionView>,
    /// For the session's layer (Linux): whatever it keeps between frames.
    pub session_data: Option<Box<dyn std::any::Any>>,
    /// Whether the window is currently set to transparent for a live session surface.
    #[cfg(any(target_os = "macos", windows))]
    session_transparent: bool,
    #[cfg(target_os = "linux")]
    buttons: Option<remoteman_ui::window_buttons::ButtonLayout>,
}

pub fn run(options: Options, mut platform: Box<dyn Platform>) {
    gpui_platform::application().run(move |cx| {
        text_input::bind_keys(cx);
        platform.init(cx);
        let opened = open_viewer_window(options, platform, cx, |v, window, cx| {
            v.close(window, cx);
            cx.quit();
            true
        });
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                eprintln!("remoteman: the window can't be opened: {e}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

/// Creates a viewer with its own navigation, engine polling and close behavior. The window opens
/// after this returns (GPUI 0.3 opens windows as a task): the task ends with it open and attached,
/// or with why it didn't open.
pub fn open_viewer_window(
    options: Options,
    platform: Box<dyn Platform>,
    cx: &mut App,
    on_close: impl Fn(&mut Viewer, &mut Window, &mut Context<Viewer>) -> bool + 'static,
) -> gpui::Task<Result<gpui::WindowHandle<Viewer>, String>> {
    let (display_id, window_bounds) = platform.bounds(cx).unwrap_or_else(|| {
        let (display, bounds) = match options.window {
            Some((w, h)) => window_placement::centered_window_bounds(gpui::size(px(w), px(h)), cx),
            None => window_placement::centered_default_window_bounds(gpui::size(px(SIZE.0), px(SIZE.1)), cx),
        };
        (display, WindowBounds::Windowed(bounds))
    });
    let app_id = options.app_id;
    let tick = platform.tick_interval();
    let own_titlebar = !cfg!(target_os = "macos") || platform.launcher();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(window_bounds),
            // A Mac's window buttons sit in the unified 52px title bar.
            titlebar: Some(TitlebarOptions {
                title: Some("remoteman".into()),
                appears_transparent: own_titlebar,
                traffic_light_position: (cfg!(target_os = "macos") && own_titlebar).then(|| gpui::point(px(16.0), px(18.0))),
            }),
            app_owns_titlebar_drag: cfg!(target_os = "macos") && own_titlebar,
            window_background: LAUNCHER_BACKDROP.window_background(),
            display_id,
            show: cfg!(not(windows)),
            focus: cfg!(not(windows)),
            window_min_size: Some(gpui::size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
            // Linux: the compositor draws no frame, the window draws its own.
            #[cfg(target_os = "linux")]
            window_decorations: Some(gpui::WindowDecorations::Client),
            app_id: app_id.map(Into::into),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(if cfg!(target_os = "macos") { "Remoteman Viewer" } else { "remoteman" });
            let view = cx.new(|cx| Viewer::new(options, platform, window, cx));
            let closing = view.clone();
            window.on_window_should_close(cx, move |window, cx| {
                closing.update(cx, |v, cx| on_close(v, window, cx))
            });
            #[cfg(target_os = "linux")]
            follow_button_layout(&view, cx);
            drive::attach(&view, window, cx);
            // The engine's news every 16 ms; the walk file every 300 ms.
            let app = view.clone();
            window
                .spawn(cx, async move |cx| {
                    let mut n = 0u32;
                    loop {
                        cx.background_executor().timer(tick).await;
                        n += 1;
                        let walk = n.is_multiple_of(19);
                        let done = cx.update(|window, cx| {
                            app.update(cx, |v, cx| {
                                if walk {
                                    v.walk_tick(window, cx);
                                }
                                if v.platform.tick(window, cx) {
                                    v.pending.store(true, Ordering::Release);
                                }
                                if v.pending.swap(false, Ordering::AcqRel) {
                                    v.refresh(window, cx);
                                    cx.notify();
                                }
                            })
                        });
                        if done.is_err() {
                            return;
                        }
                    }
                })
                .detach();
            view
        },
    );
    cx.spawn(async move |cx| {
        let window = opened.await.map_err(|error| error.to_string())?;
        window.update(cx, |v, window, cx| v.attach(window, cx)).map_err(|error| error.to_string())?;
        Ok(window)
    })
}

/// The titlebar's buttons follow the desktop's layout, from the Settings portal, and its changes.
/// With no portal, or none within a second, they are minimize, maximize and close on the right.
#[cfg(target_os = "linux")]
fn follow_button_layout(view: &Entity<Viewer>, cx: &mut App) {
    use remoteman_ui::window_buttons::ButtonLayout;
    view.update(cx, |_, cx| {
        cx.spawn(async move |this, cx| {
            remoteman_ui::frame::watch_button_layout(|layout| {
                let _ = this.update(cx, |view, cx| {
                    view.buttons = Some(ButtonLayout::parse(&layout));
                    cx.notify();
                });
            })
            .await;
            let _ = this.update(cx, |view, cx| {
                view.buttons.get_or_insert_with(ButtonLayout::default);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |view, cx| {
                if view.buttons.is_none() {
                    view.buttons = Some(ButtonLayout::default());
                    cx.notify();
                }
            });
        })
        .detach();
    });
}

impl Viewer {
    fn new(options: Options, mut platform: Box<dyn Platform>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pending = Arc::new(AtomicBool::new(false));
        let flag = pending.clone();
        // Not now: this may be in the middle of a call into the engine. Read the state later.
        let failed = platform.start(Box::new(move || flag.store(true, Ordering::Release))).err();
        platform.say(&match &failed {
            Some(why) => format!("window: the engine didn't start: {why}"),
            None => "window: made, engine started".into(),
        });
        let palette = Palette::build(options.theme, remoteman_ui::AccentColor::Blue, LAUNCHER_BACKDROP, &Default::default(), window.appearance());
        cx.observe_window_appearance(window, |v, window, cx| {
            v.palette = Palette::build(v.flavor, v.accent, v.backdrop, &Default::default(), window.appearance());
            v.tell_dark(window, cx);
            cx.notify();
        })
        .detach();
        #[cfg(target_os = "macos")]
        if drive::on() {
            cx.observe_window_activation(window, |_, _, cx| cx.notify()).detach();
        }
        let input = |placeholder: &str, cx: &mut Context<Self>| cx.new(|cx| TextInput::new(placeholder, cx));
        let name_input = input("Name", cx);
        cx.subscribe(&name_input, |v, _, _: &text_input::Changed, cx| v.name_changed(cx)).detach();
        let walk = std::env::var_os("REMOTEMAN_WALK_FILE").filter(|_| options.engine.iter().any(|w| w == "--ui")).map(|p| (p.into(), String::new()));
        Self {
            failed,
            state: Value::Null,
            selected: String::new(),
            viewing_computer: None,
            filter: crate::overview::ComputerFilter::All,
            platform,
            flavor: options.theme,
            asked: options.theme,
            accent: Default::default(),
            backdrop: LAUNCHER_BACKDROP,
            palette,
            pending,
            open_menu: None,
            pair_input: input(if cfg!(target_os = "macos") { "workshop.local" } else { "workshop.local or 192.168.1.20" }, cx),
            #[cfg(target_os = "macos")]
            pair_name_input: input("Name", cx),
            address_input: input(if cfg!(target_os = "macos") { "192.168.1.20" } else { "Address" }, cx),
            password_input: input(label("Password", "Passwort"), cx),
            name_input,
            relay: crate::relay_ui::RelayInputs::new(cx),
            remember: None,
            name_for: String::new(),
            name_typed: 0,
            dialog_key: String::new(),
            toast_closed: None,
            walk,
            focus: cx.focus_handle(),
            closing: false,
            session_view: options.session,
            session_data: None,
            #[cfg(any(target_os = "macos", windows))]
            session_transparent: false,
            #[cfg(target_os = "linux")]
            buttons: None,
        }
    }

    /// The window is made: the engine is given it (sessions are shown in it from now on), and
    /// told the theme.
    fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.platform.shown(window) {
            Err(e) if self.failed.is_none() => self.failed = Some(e),
            _ => {}
        }
        self.focus.focus(window, cx);
        self.tell_dark(window, cx);
        self.refresh(window, cx);
    }

    /// The look chosen in the settings (an engine that keeps one says it): the palette, and what
    /// the compositor does behind the window. The window stays see-through to the compositor
    /// with a solid backdrop too, as a session's picture is on a surface under it; only the
    /// blur goes.
    fn take_look(&mut self, state: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let Some(look) = state.o("settings").get("look").filter(|l| l.is_object()) else { return };
        let (flavor, backdrop, accent) = remoteman_ui::theme::look_of(look.s("theme"), look.s("backdrop"), look.s("accent"));
        // A Mac's session window stays opaque: the picture is all it shows.
        let backdrop = if cfg!(target_os = "macos") && state.b("sessionWindow") { BackdropMode::Solid } else { backdrop };
        let flavor = if self.asked == ThemeFlavor::System { flavor } else { self.asked };
        if (flavor, accent, backdrop) == (self.flavor, self.accent, self.backdrop) {
            return;
        }
        #[cfg(target_os = "linux")]
        if backdrop != self.backdrop {
            window.set_background_appearance(backdrop.framed_window_background());
        }
        #[cfg(any(target_os = "macos", windows))]
        if backdrop != self.backdrop && !self.session_transparent {
            window.set_background_appearance(backdrop.window_background());
        }
        (self.flavor, self.accent, self.backdrop) = (flavor, accent, backdrop);
        self.palette = Palette::build(flavor, accent, backdrop, &Default::default(), window.appearance());
        self.tell_dark(window, cx);
        cx.notify();
    }

    fn tell_dark(&mut self, _: &mut Window, _: &mut Context<Self>) {
        let dark = self.palette.is_dark;
        self.platform.command(&cmd("dark", json!({"on": dark})));
    }

    /// The window is closing: where it is is kept for the next start, and the engine stops.
    pub fn close(&mut self, window: &Window, cx: &App) {
        if self.closing {
            return;
        }
        self.closing = true;
        let code = self.platform.close(window, cx);
        self.platform.say(&format!("window: closed, leaving with {code}"));
        CODE.store(code, Ordering::Relaxed);
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.platform.state() {
            self.take(state, window, cx);
        }
    }

    /// Hand the engine's state to the window: do what only the window can do, and keep it.
    fn take(&mut self, mut state: Value, window: &mut Window, cx: &mut Context<Self>) {
        if state.is_null() || self.closing {
            return;
        }
        let effects = state.get_mut("effects").map(Value::take).unwrap_or(Value::Null);
        for effect in effects.as_array().map(Vec::as_slice).unwrap_or(&[]) {
            self.effect(effect, window, cx);
        }
        if self.closing {
            // What the window shows stays as it is while it goes.
            return;
        }
        self.take_look(&state, window, cx);
        let screen = state.o("screen");
        let kind = screen.s("kind").to_owned();
        #[cfg(any(target_os = "macos", windows))]
        {
            let session = state.o("session");
            let has_live_surface = session.b("shown")
                || (session.b("automated") && session.b("active") && session.s("report").is_empty());
            let want_transparent = kind == "session" && self.session_view.is_some() && has_live_surface;
            if want_transparent != self.session_transparent {
                self.session_transparent = want_transparent;
                window.set_background_appearance(if want_transparent {
                    gpui::WindowBackgroundAppearance::Transparent
                } else {
                    self.backdrop.window_background()
                });
            }
        }
        let problem_kind = screen.o("problem").s("kind").to_owned();
        let prev_problem_kind = self.state.o("screen").o("problem").s("kind").to_owned();
        if kind != self.state.o("screen").s("kind") || (kind == "problem" && problem_kind != prev_problem_kind) {
            self.platform.say(&format!("screen: {kind}"));
            // What was being typed belongs to the page that was.
            let is_locked = kind == "problem" && problem_kind == "locked";
            self.password_input.update(cx, |i, cx| {
                i.set_text("", cx);
                i.set_masked(is_locked, cx);
                if is_locked {
                    i.set_placeholder(label("Password", "Passwort"), cx);
                }
            });
            if is_locked {
                self.password_input.read(cx).focus_handle(cx).focus(window, cx);
            }
            self.remember = None;
            self.open_menu = None;
        }
        // A computer's page: its name, to change.
        if kind == "computer" {
            let address = screen.s("address").to_owned();
            if address != self.name_for {
                let name = state.a("computers").iter().find(|c| c.s("address") == address).map(|c| c.s("name").to_owned()).unwrap_or_default();
                self.name_for = address;
                self.name_input.update(cx, |i, cx| i.set_text(&name, cx));
            }
        } else {
            self.name_for.clear();
        }
        // A new dialog starts with what it is about.
        let key = crate::dialogs::key(&state);
        if key != self.dialog_key {
            let d = state.o("dialog");
            let (was, now) = (crate::dialogs::kind_of(&self.dialog_key).to_owned(), crate::dialogs::kind_of(&key).to_owned());
            if now != was {
                let address = d.s("address").to_owned();
                self.pair_input.update(cx, |i, cx| i.set_text(&address, cx));
                #[cfg(target_os = "macos")]
                if now == "pair" { self.pair_name_input.update(cx, |i, cx| i.set_text("", cx)); }
                if now == "pair" { self.relay.clear_pair_fp(cx); }
                let short = address.strip_suffix(":7791").unwrap_or(&address).to_owned();
                self.address_input.update(cx, |i, cx| i.set_text(&short, cx));
                match now.as_str() {
                    "pair" => self.pair_input.read(cx).focus_handle(cx).focus(window, cx),
                    "address" => self.address_input.read(cx).focus_handle(cx).focus(window, cx),
                    "second-factor" => {
                        self.password_input.update(cx, |i, cx| {
                            i.set_masked(false, cx);
                            i.set_placeholder("123456", cx);
                        });
                        self.password_input.read(cx).focus_handle(cx).focus(window, cx);
                    }
                    _ => self.focus.focus(window, cx),
                }
            }
            // A code that was wrong, or a dialog that is over: clear the field; only reset
            // `remember` when entering/leaving the dialog, not on a wrong code retry.
            if now == "second-factor" || was == "second-factor" {
                self.password_input.update(cx, |i, cx| {
                    i.set_text("", cx);
                    if now == "second-factor" {
                        i.set_masked(false, cx);
                        i.set_placeholder("123456", cx);
                    }
                });
                if now != was {
                    self.remember = None;
                }
            }
            self.dialog_key = key;
            self.open_menu = None;
        }
        if state.get("toast") != self.state.get("toast") { self.toast_closed = None; }
        let computers = state.a("computers");
        if kind == "overview" {
            let addr = screen.s("address");
            let chosen = if !addr.is_empty() && computers.iter().any(|c| c.s("address") == addr) {
                Some(addr.to_owned())
            } else {
                computers.first().map(|c| c.s("address").to_owned())
            };
            self.viewing_computer = chosen;
        } else if kind == "computer" {
            let addr = screen.s("address");
            if !addr.is_empty() {
                self.viewing_computer = Some(addr.to_owned());
            }
        } else if kind == "settings" {
            self.viewing_computer = None;
        } else if matches!(kind.as_str(), "" | "computers")
            && let Some(addr) = self.viewing_computer.as_deref()
            && !computers.iter().any(|c| c.s("address") == addr)
        {
            self.viewing_computer = None;
        }
        if matches!(kind.as_str(), "computers" | "overview") && !computers.iter().any(|c| c.s("address") == self.selected) {
            self.selected = computers.first().map(|c| c.s("address").to_owned()).unwrap_or_default();
        }
        self.state = state;
    }

    /// Address of the computer currently shown on Overview or per-computer Settings, if present.
    pub(crate) fn active_computer(&self) -> Option<String> {
        let kind = self.state.o("screen").s("kind");
        let computers = self.state.a("computers");
        let exists = |addr: &str| !addr.is_empty() && computers.iter().any(|c| c.s("address") == addr);
        if kind == "computer" {
            let addr = self.state.o("screen").s("address");
            exists(addr).then(|| addr.to_owned())
        } else if matches!(kind, "" | "computers" | "overview") {
            self.viewing_computer.clone().filter(|addr| exists(addr))
        } else {
            None
        }
    }

    /// Whether the focused Overview page is currently displayed.
    pub(crate) fn is_overview(&self) -> bool {
        matches!(self.state.o("screen").s("kind"), "" | "computers" | "overview") && self.active_computer().is_some()
    }

    /// Navigate to a computer's Overview page without altering the engine screen when already on `computers`.
    pub(crate) fn open_overview(&mut self, address: String, window: &mut Window, cx: &mut Context<Self>) {
        self.selected.clone_from(&address);
        self.viewing_computer = Some(address);
        if self.state.o("screen").s("kind") == "computer" {
            self.command(&cmd("back", Value::Null), window, cx);
        } else {
            cx.notify();
        }
    }

    /// Navigate to the All Computers grid.
    pub(crate) fn show_all_computers(&mut self, platform_page: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.viewing_computer = None;
        if cfg!(target_os = "macos") && platform_page {
            self.command(&cmd("computers", Value::Null), window, cx);
            return;
        }
        match self.state.o("screen").s("kind") {
            "" | "computers" => cx.notify(),
            "connecting" => self.command(&cmd("cancel-connect", Value::Null), window, cx),
            _ => self.command(&cmd("back", Value::Null), window, cx),
        }
    }

    fn effect(&mut self, e: &Value, window: &mut Window, cx: &mut Context<Self>) {
        self.platform.say(&format!("effect: {e}"));
        if self.platform.effect(e, window) {
            return;
        }
        match e.s("do") {
            "minimise" => window.minimize_window(),
            "maximise" => window.zoom_window(),
            "close" | "quit" => {
                self.close(window, cx);
                window.remove_window();
                cx.quit();
            }
            "title" => window.set_window_title(e.s("text")),
            "focus-launcher" => self.focus.focus(window, cx),
            _ => {}
        }
    }

    pub fn command(&mut self, v: &Value, window: &mut Window, cx: &mut Context<Self>) {
        if v.is_null() {
            return;
        }
        if !self.name_for.is_empty() { self.rename(cx); }
        if !self.platform.command(v) {
            self.platform.say(&format!("the engine didn't take {v}"));
        }
        self.refresh(window, cx);
        cx.notify();
    }

    /// A button's press, as the engine's command.
    pub fn act(cx: &Context<Self>, what: &str, more: Value) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let v = cmd(what, more);
        cx.listener(move |app, _: &ClickEvent, window, cx| app.command(&v, window, cx))
    }

    /// A switch's or a drop-down's change, as the engine's command made from what it became.
    pub fn with<T: 'static>(cx: &Context<Self>, make: impl Fn(T) -> Value + 'static) -> impl Fn(T, &mut Window, &mut App) + 'static {
        let app = cx.entity().downgrade();
        move |value, window, cx| {
            let v = make(value);
            let _ = app.update(cx, |app, cx| app.command(&v, window, cx));
        }
    }

    /// What opens and closes the menu `id`.
    pub fn menu_open(cx: &Context<Self>, id: &str) -> impl Fn(bool, &mut Window, &mut App) + 'static {
        let app = cx.entity().downgrade();
        let id = id.to_owned();
        move |open, _, cx| {
            let _ = app.update(cx, |app, cx| {
                if open {
                    app.open_menu = Some(id.clone());
                } else if app.open_menu.as_deref() == Some(id.as_str()) {
                    app.open_menu = None;
                }
                cx.notify();
            });
        }
    }

    pub fn is_open(&self, id: &str) -> bool {
        self.open_menu.as_deref() == Some(id)
    }

    /// A computer's name was typed into: renamed once the typing has stopped for a moment.
    fn name_changed(&mut self, cx: &mut Context<Self>) {
        self.name_typed += 1;
        let typed = self.name_typed;
        cx.spawn(async move |app, cx| {
            cx.background_executor().timer(Duration::from_millis(700)).await;
            let _ = app.update(cx, |app, cx| {
                if app.name_typed == typed {
                    app.rename(cx);
                }
            });
        })
        .detach();
    }

    fn rename(&mut self, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).text().trim().to_owned();
        let known = self.state.a("computers").iter().find(|c| c.s("address") == self.name_for).map(|c| c.s("name").to_owned());
        if name.is_empty() || self.name_for.is_empty() || known.as_deref() == Some(name.as_str()) {
            return;
        }
        self.platform.command(&cmd("rename", json!({"address": self.name_for, "name": name})));
        self.pending.store(true, Ordering::Release);
    }

    pub fn remembering(&self) -> bool {
        self.remember.unwrap_or_else(|| self.state.b("remember"))
    }

    pub fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.password_input.read(cx).text().to_owned();
        let v = cmd("unlock", json!({"password": password, "remember": self.remembering()}));
        self.command(&v, window, cx);
    }

    /// For tests: the walk file's next step, if it has one.
    fn walk_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((file, last)) = &mut self.walk else { return };
        let step = std::fs::read_to_string(&*file).map(|s| s.trim().to_owned()).unwrap_or_default();
        if step.is_empty() || step == *last {
            return;
        }
        *last = step.clone();
        // A step's name, or an engine command as JSON (`{"do": "fullscreen"}`).
        let v = if step.starts_with('{') { serde_json::from_str(&step).unwrap_or(Value::Null) } else { cmd("walk", json!({"step": step})) };
        self.command(&v, window, cx);
    }

    /// The keys the window takes itself: Escape closes a menu or a dialog, Enter presses a
    /// dialog's (or the locked page's) main button.
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" if self.open_menu.is_some() => {
                self.open_menu = None;
                cx.notify();
            }
            "escape" if !self.dialog_key.is_empty() => crate::dialogs::cancel(self, window, cx),
            "enter" if !self.dialog_key.is_empty() => crate::dialogs::primary(self, window, cx),
            #[cfg(target_os = "macos")]
            "tab" if self.state.o("dialog").s("kind") == "pair" => {
                let address = self.pair_input.read(cx).focus_handle(cx);
                let name = self.pair_name_input.read(cx).focus_handle(cx);
                if address.is_focused(window) { name.focus(window, cx); } else { address.focus(window, cx); }
            }
            "enter" if self.state.o("screen").o("problem").s("kind") == "locked" => self.unlock(window, cx),
            "up" | "down" | "enter" if cfg!(target_os = "macos") && self.open_menu.is_none()
                && self.dialog_key.is_empty() && self.state.o("screen").s("kind") == "computers" && !self.is_overview() => {
                let rows = self.state.a("computers");
                if rows.is_empty() { return; }
                let index = rows.iter().position(|c| c.s("address") == self.selected).unwrap_or(0);
                match event.keystroke.key.as_str() {
                    "enter" => self.command(&cmd("connect", json!({"address":self.selected})), window, cx),
                    direction => {
                        let next = if direction == "up" { index.saturating_sub(1) } else { (index + 1).min(rows.len()-1) };
                        self.selected = rows[next].s("address").to_owned();
                        cx.notify();
                    }
                }
            }
            "escape" if cfg!(target_os = "macos") && self.is_overview() => {
                self.viewing_computer = None;
                if self.state.o("screen").s("kind") == "overview" {
                    self.command(&cmd("back", Value::Null), window, cx);
                } else {
                    cx.notify();
                }
            }
            "escape" if cfg!(target_os = "macos") && !matches!(self.state.o("screen").s("kind"), "computers" | "session") => {
                self.command(&cmd("back", Value::Null), window, cx)
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    pub fn dismiss_toast(&mut self, cx: &mut Context<Self>) {
        self.toast_closed = self.state.get("toast").and_then(Value::as_str).map(str::to_owned);
        cx.notify();
    }
}

impl Focusable for Viewer {
    fn focus_handle(&self, _: &App) -> FocusHandle { self.focus.clone() }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(target_os = "macos")]
        drive::begin_window_frame(window);
        #[cfg(not(target_os = "macos"))]
        drive::begin_frame();
        let p = self.palette;
        let mut root = div()
            .id("viewer")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .font_family(".SystemUIFont")
            .text_color(p.text);
        if let Some(page) = self.platform.foreground_page(window, cx) {
            let overlays = self.overlays(window, cx);
            let content = crate::pages::body(self, window, cx, Some(page));
            let titlebar = self.titlebar(true, window, cx);
            root = root.child(shell::shell_window(titlebar, content, None, overlays, &p));
            drive::end_frame();
            return self.frame(root, window);
        }
        root = root.on_key_down(cx.listener(Self::key));
        let kind = self.state.o("screen").s("kind").to_owned();
        if kind == "session" {
            drive::text("session");
            match self.session_view {
                // The session's layer, over the platform's picture.
                Some(session) => root = root.child(session(self, window, cx)),
                // The engine's pane is under it: GPUI's layer is composed over child windows, so
                // it draws nothing here at all (any colour would lie over the picture).
                None => {
                    drive::end_frame();
                    return root.into_any_element();
                }
            }
            for overlay in self.overlays(window, cx) {
                root = root.child(overlay);
            }
        } else if cfg!(target_os = "macos") && self.state.b("sessionWindow") {
            // A Mac's session window, while it connects, is the page alone under the system's bar.
            let body: AnyElement = match &self.failed {
                Some(why) => div().flex_1().bg(p.main_bg).p(px(32.0)).child(remoteman_ui::app_window::words(&format!("{} {why}", label("remoteman can't start:", "Remoteman kann nicht gestartet werden:")), &p)).into_any_element(),
                None => div().size_full().bg(p.main_bg).child(crate::pages::body(self, window, cx, None)).into_any_element(),
            };
            root = root.child(body);
            for overlay in self.overlays(window, cx) {
                root = root.child(overlay);
            }
        } else {
            let body: AnyElement = match &self.failed {
                Some(why) => div().size_full().p(px(32.0)).child(remoteman_ui::app_window::words(&format!("{} {why}", label("remoteman can't start:", "Remoteman kann nicht gestartet werden:")), &p)).into_any_element(),
                None => crate::pages::body(self, window, cx, None),
            };
            let titlebar = self.titlebar(false, window, cx);
            let bar = crate::pages::floating_bar(self, cx);
            let overlays = self.overlays(window, cx);
            root = root.child(shell::shell_window(titlebar, body, bar, overlays, &p));
        }
        drive::end_frame();
        self.frame(root, window)
    }
}

impl Viewer {
    fn overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette;
        let mut out = Vec::new();
        if let Some(toast) = self.state.get("toast").and_then(Value::as_str).filter(|t| self.toast_closed.as_deref() != Some(*t)) {
            let toast = toast.to_owned();
            out.push(remoteman_ui::app_window::toast(&toast, &p, cx.listener(|v, _: &ClickEvent, _, cx| v.dismiss_toast(cx))));
        }
        if let Some(dialog) = crate::dialogs::dialog(self, window, cx) {
            out.push(dialog);
        }
        out
    }

    fn titlebar(&mut self, platform_page: bool, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let chrome = self.title_bar_chrome(window, cx);
        crate::pages::titlebar(self, platform_page, &chrome, cx)
    }

    #[cfg(target_os = "macos")]
    fn title_bar_chrome(&self, window: &Window, _cx: &mut Context<Self>) -> shell::TitleBarChrome {
        shell::TitleBarChrome::macos(window.is_fullscreen())
    }

    #[cfg(windows)]
    fn title_bar_chrome(&self, window: &Window, _cx: &mut Context<Self>) -> shell::TitleBarChrome {
        shell::TitleBarChrome::windows(window.is_maximized())
    }

    #[cfg(target_os = "linux")]
    fn title_bar_chrome(&self, window: &Window, cx: &mut Context<Self>) -> shell::TitleBarChrome {
        let layout = self.buttons.clone().unwrap_or_default();
        let corner = if self.palette.main_bg.a < 1.0 { remoteman_ui::frame::corner_radius(window) } else { px(0.0) };
        let view = cx.entity().downgrade();
        let on_close: shell::OnClose = std::rc::Rc::new(move |window, cx| {
            let _ = view.update(cx, |v, cx| v.close(window, cx));
            window.remove_window();
            cx.quit();
        });
        shell::TitleBarChrome::linux(layout, window.is_maximized(), corner, on_close)
    }

    /// Windows caption buttons for the floating session pill (hidden in full screen), wired to
    /// Windows' hit-test areas so Snap Layouts and native minimize/maximize/close work.
    #[cfg(windows)]
    pub fn window_buttons(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> Option<gpui::Div> {
        use gpui::WindowControlArea;
        use remoteman_ui::window_buttons::{WindowButton, window_buttons};
        if self.state.b("fullscreen") || window.is_fullscreen() {
            return None;
        }
        let hook = |button: WindowButton, el: gpui::Stateful<gpui::Div>| {
            el.window_control_area(match button {
                WindowButton::Minimize => WindowControlArea::Min,
                WindowButton::Maximize => WindowControlArea::Max,
                WindowButton::Close => WindowControlArea::Close,
            })
        };
        Some(window_buttons(&[WindowButton::Minimize, WindowButton::Maximize, WindowButton::Close], window.is_maximized(), &self.palette, &hook))
    }

    /// The window's own buttons, for the session's pill (which stands in for the title bar): all
    /// of the desktop's layout, in its order.
    #[cfg(target_os = "linux")]
    pub fn window_buttons(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::Div> {
        use gpui::StatefulInteractiveElement as _;
        use remoteman_ui::window_buttons::WindowButton;
        let layout = self.buttons.clone().unwrap_or_default();
        let buttons: Vec<WindowButton> = layout.left.iter().chain(layout.right.iter()).copied().collect();
        if buttons.is_empty() {
            return None;
        }
        let view = cx.entity().downgrade();
        let hook = move |button: WindowButton, el: gpui::Stateful<gpui::Div>| {
            let view = view.clone();
            el.on_click(move |_, window, cx| match button {
                WindowButton::Minimize => window.minimize_window(),
                WindowButton::Maximize => window.zoom_window(),
                WindowButton::Close => {
                    let _ = view.update(cx, |v, cx| v.close(window, cx));
                    window.remove_window();
                    cx.quit();
                }
            })
            // A press on a button is not the start of a move.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        Some(remoteman_ui::window_buttons::window_buttons(&buttons, window.is_maximized(), &self.palette, &hook))
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn frame(&mut self, root: gpui::Stateful<gpui::Div>, _window: &mut Window) -> gpui::AnyElement {
        root.into_any_element()
    }

    /// Linux: the frame the window draws itself (shadow, rounded corners, resizing edges), and
    /// the blur under it.
    #[cfg(target_os = "linux")]
    fn frame(&mut self, root: gpui::Stateful<gpui::Div>, window: &mut Window) -> gpui::AnyElement {
        let p = self.palette;
        // In a session the window is clear over the picture's surface: no shadow across it.
        let shadow = self.state.o("screen").s("kind") != "session";
        remoteman_ui::frame::framed_with(div().size_full().child(root), &p, window, shadow).into_any_element()
    }
}
