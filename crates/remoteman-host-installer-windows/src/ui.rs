//! The pages, drawn with GPUI through `remoteman-ui` in Guesthouse's look (its installer's: a
//! titlebar of our own, a heading and a line under it, a card of numbered rows, the buttons in a
//! footer at the bottom right, Frosted Glass, light or dark as Windows is or `--theme` says):
//!
//! - installing: what will be installed and where (Install), then each step as it goes, then
//!   done (Open Remoteman Host; the viewer's: Open remoteman) or what failed and where the log is;
//! - uninstalling: what will be removed (Remove), each step, done or failed.
//!
//! The words are the host's or the viewer's (`product()`); the pages are the same.
//!
//! The steps run on a thread of their own (src/engine.rs); the window takes their events from a
//! channel at each frame while they run. The window can't be closed while they run.
//!
//! The test scripts (test/walk.ps1) read and press the pages through `remoteman_ui::drive`.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use gpui::{
    AnyElement, AppContext, Context, IntoElement, Render, TitlebarOptions, Window, WindowBounds,
    WindowOptions, px,
};
use remoteman_ui::setup::{self, NoticeKind, Row, State, badge, button, caption, card, check_box, heading, notice_banner, row};
use remoteman_ui::{AccentColor, drive, BackdropMode, CustomThemeColors, Palette, ThemeFlavor, window_placement};

use crate::archive::Archive;
use crate::engine::{self, Ctx, Event, Facts, Mode, Outcome, StepId, StepInfo};
use crate::{Product, log, product, system};

/// Exit codes the starter acts on (src/launch.rs).
pub const EXIT_DONE: i32 = 0;
pub const EXIT_FAILED: i32 = 1;
pub const EXIT_CANCELLED: i32 = 2;
/// Done, and open Remoteman Host (its window).
pub const EXIT_OPEN_APP: i32 = 10;
/// Done, and start Remoteman Host in the background, as at sign-in, so that its icon is there now.
pub const EXIT_START_APP: i32 = 11;

static EXIT: AtomicI32 = AtomicI32::new(EXIT_CANCELLED);
/// The steps are running: the window stays open.
static BUSY: AtomicBool = AtomicBool::new(false);
static ENGINE: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

/// The window's size in its own units, and the least it can be.
const SIZE: (f32, f32) = (720.0, 680.0);
const MIN_SIZE: (f32, f32) = (560.0, 520.0);

#[derive(Clone)]
pub struct Start {
    ctx: Ctx,
    facts: Facts,
    plan: Vec<StepInfo>,
    flavor: ThemeFlavor,
}

pub fn run(args: &crate::Args) -> i32 {
    let source = args.source.clone().unwrap_or_else(|| std::env::current_exe().expect("this exe"));
    let ctx = Ctx::new(args, source);
    let archive = Archive::open(&ctx.source);
    if ctx.mode == Mode::Install && archive.is_err() {
        let e = archive.err().map(|e| e.to_string()).unwrap_or_default();
        log::say(&format!("pages: {e}"));
        system::message(&format!("{} can't be installed from this file: {e}", product().name()));
        return EXIT_FAILED;
    }
    let facts = engine::facts(&ctx, archive.as_ref().ok());
    let plan = engine::plan(&ctx, &facts);
    let flavor = match args.theme.as_deref() {
        Some("dark") => ThemeFlavor::Dark,
        Some("light") => ThemeFlavor::Light,
        _ => ThemeFlavor::System,
    };
    log::say(&format!("pages: {:?}{}, {} steps, installed now: {:?}", ctx.mode, if ctx.dry_run { " (dry run)" } else { "" }, plan.len(), facts.installed));
    open_window(Start { ctx, facts, plan, flavor });
    // The window can't close while the steps run; should it have gone some other way, they
    // are let finish.
    if let Some(engine) = ENGINE.lock().unwrap().take() {
        log::say("pages: waiting for the steps to finish");
        let _ = engine.join();
    }
    let code = EXIT.load(Ordering::SeqCst);
    log::say(&format!("pages: closed ({code})"));
    code
}

fn window_title(start: &Start) -> String {
    let name = product().name();
    if start.ctx.mode == Mode::Uninstall { format!("Remove {name}") } else { format!("{name} setup") }
}

fn open_window(start: Start) {
    gpui_platform::application().run(move |cx| {
        let title = window_title(&start);
        let (display_id, bounds) = window_placement::centered_window_bounds(gpui::Size::new(px(SIZE.0), px(SIZE.1)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some(title.clone().into()), appears_transparent: true, traffic_light_position: None }),
                window_background: BackdropMode::FrostedGlass.window_background(),
                display_id,
                window_min_size: Some(gpui::Size::new(px(MIN_SIZE.0), px(MIN_SIZE.1))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title(&title);
                window_placement::place_window_centered_on_cursor_monitor(window, SIZE.0, SIZE.1);
                let view = cx.new(|_| Installer::new(start.clone()));
                let entity = view.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    if !BUSY.load(Ordering::SeqCst) {
                        return true;
                    }
                    log::say("pages: the window's close was refused while the steps run");
                    entity.update(cx, |v, cx| {
                        v.close_refused = true;
                        cx.notify();
                    });
                    false
                });
                drive::attach(&view, window, cx);
                view
            },
        );
        cx.spawn(async move |cx| {
            let opened = opened.await;
            cx.update(|cx| {
                if let Err(e) = opened {
                    log::say(&format!("pages: the window couldn't open: {e}"));
                    EXIT.store(EXIT_FAILED, Ordering::SeqCst);
                    cx.quit();
                    return;
                }
                cx.activate(true);
            });
        })
        .detach();
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Welcome,
    Running,
    Done,
    Failed,
}

pub struct Installer {
    start: Start,
    page: Page,
    rows: Vec<Row>,
    outcome: Option<Outcome>,
    close_refused: bool,
    /// The checkbox: install Steam's sound devices from the Steam folder.
    install_steam: bool,
    /// Whether Steam's sound devices can be installed here, asked once.
    steam_installable: bool,
}

impl Installer {
    fn new(start: Start) -> Self {
        let rows = start.plan.iter().map(|_| Row { state: State::Waiting, detail: None, word: None }).collect();
        // Steam is here and its sound devices aren't: they can be installed from its folder.
        let steam_installable = product() == Product::Host
            && start.ctx.mode == Mode::Install
            && crate::steam::detect(crate::steam::registry_steam_dir(), &crate::steam::driver_store()).installable();
        Installer { start, page: Page::Welcome, rows, outcome: None, close_refused: false, install_steam: true, steam_installable }
    }

    fn palette(&self, window: &Window) -> Palette {
        Palette::build(self.start.flavor, AccentColor::Blue, BackdropMode::FrostedGlass, &CustomThemeColors::default(), window.appearance())
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Welcome {
            return;
        }
        log::say("pages: go");
        self.page = Page::Running;
        BUSY.store(true, Ordering::SeqCst);
        let (send, receive) = mpsc::channel();
        let (mut ctx, facts) = (self.start.ctx.clone(), self.start.facts.clone());
        ctx.install_steam = self.install_steam;
        let spawned = std::thread::Builder::new().name("steps".into()).spawn(move || {
            let mut emit = |e: Event| {
                let _ = send.send(e);
            };
            engine::run(&ctx, &facts, &mut emit);
        });
        match spawned {
            Ok(handle) => *ENGINE.lock().unwrap() = Some(handle),
            Err(e) => {
                BUSY.store(false, Ordering::SeqCst);
                EXIT.store(EXIT_FAILED, Ordering::SeqCst);
                self.page = Page::Failed;
                self.outcome = Some(Outcome { ok: false, failed: None, log: log::path(), at_restart: 0 });
                log::say(&format!("pages: the steps couldn't start: {e}"));
                cx.notify();
                return;
            }
        }
        let entity = cx.entity();
        window
            .spawn(cx, async move |cx| {
                loop {
                    let mut batch = Vec::new();
                    let mut ended = false;
                    loop {
                        match receive.try_recv() {
                            Ok(event) => batch.push(event),
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                ended = true;
                                break;
                            }
                        }
                    }
                    if !batch.is_empty() || ended {
                        let mut finished = false;
                        let _ = cx.update(|window, app| {
                            entity.update(app, |view, cx| {
                                for event in batch {
                                    finished |= view.apply(event, window);
                                }
                                // The steps' thread ended without saying it had finished.
                                if ended && !finished && BUSY.swap(false, Ordering::SeqCst) {
                                    view.page = Page::Failed;
                                    EXIT.store(EXIT_FAILED, Ordering::SeqCst);
                                }
                                cx.notify();
                            });
                        });
                        if finished || ended {
                            break;
                        }
                    }
                    cx.background_executor().timer(Duration::from_millis(16)).await;
                }
            })
            .detach();
        cx.notify();
    }

    /// One of the steps' events; true once they have finished.
    fn apply(&mut self, event: Event, window: &mut Window) -> bool {
        let index = |id: StepId| self.start.plan.iter().position(|s| s.id == id);
        match event {
            Event::Started(id) => {
                if let Some(i) = index(id) {
                    self.rows[i].state = State::Working;
                }
            }
            Event::Detail(id, line) => {
                if let Some(i) = index(id) {
                    self.rows[i].detail = Some(line);
                }
            }
            Event::Done(id, word, detail) => {
                if let Some(i) = index(id) {
                    self.rows[i].state = State::Done;
                    self.rows[i].word = Some(word);
                    self.rows[i].detail = detail;
                }
            }
            Event::Failed(id, reason) => {
                if let Some(i) = index(id) {
                    self.rows[i].state = State::Failed;
                    self.rows[i].word = Some("Failed".into());
                    self.rows[i].detail = Some(reason);
                }
            }
            Event::Finished(outcome) => {
                BUSY.store(false, Ordering::SeqCst);
                self.close_refused = false;
                self.page = if outcome.ok { Page::Done } else { Page::Failed };
                let code = match (outcome.ok, self.start.ctx.mode == Mode::Install && self.start.facts.has_app) {
                    (true, true) => EXIT_START_APP,
                    (true, false) => EXIT_DONE,
                    (false, _) => EXIT_FAILED,
                };
                EXIT.store(code, Ordering::SeqCst);
                self.outcome = Some(outcome);
                window.activate_window();
                return true;
            }
        }
        false
    }

    /// Closes the window, with `code` as the exit code if one is given; not while the steps run.
    fn close(&mut self, code: Option<i32>, window: &mut Window, cx: &mut Context<Self>) {
        if BUSY.load(Ordering::SeqCst) {
            return;
        }
        if let Some(code) = code {
            EXIT.store(code, Ordering::SeqCst);
        }
        window.remove_window();
        cx.quit();
    }

    fn open_log(&self) {
        // In Notepad, named: what a .log opens with may be nothing, or ask (Explorer showed
        // "Open with" here).
        if let Some(outcome) = &self.outcome {
            let notepad = system::windows_dir().join(r"System32\notepad.exe");
            let opened = system::start(&notepad, &[&outcome.log.to_string_lossy()]);
            log::say(&format!("pages: the log opened in Notepad ({}): {opened:?}", outcome.log.display()));
        }
    }
}

impl Render for Installer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drive::begin_frame();
        let p = self.palette(window);
        let start = self.start.clone();
        let uninstall = start.ctx.mode == Mode::Uninstall;
        let name = product().name();
        let mut parts: Vec<AnyElement> = Vec::new();
        if start.ctx.dry_run {
            let msg = if uninstall {
                format!("Nothing on this PC is changed. What would be done is written to {}; the folder deleted is the dry run's own, {}.", log::path().display(), start.ctx.dir.display())
            } else {
                format!("Nothing on this PC is changed. What would be done is written to {}; the files are unpacked into {}.", log::path().display(), start.ctx.dir.display())
            };
            parts.push(notice_banner(NoticeKind::Warning, Some("Dry run"), &msg, &p));
        }
        let mut buttons: Vec<AnyElement> = Vec::new();
        match (self.page, uninstall) {
            (Page::Welcome, false) => self.welcome(&start, &p, &mut parts, &mut buttons, cx),
            (Page::Welcome, true) => self.confirm(&start, &p, &mut parts, &mut buttons, cx),
            (Page::Running, _) => setup::progress(
                &if uninstall { format!("Removing {name}") } else { format!("Installing {name}") },
                "This takes a minute or so. The window can be closed when it is done.",
                self.close_refused.then_some("It can't be stopped half way: the window closes when it is done."),
                self.steps(&start, &p),
                &p,
                &mut parts,
                &mut buttons,
            ),
            (Page::Done, _) => self.done(&start, &p, &mut parts, &mut buttons, cx),
            (Page::Failed, _) => self.failed(&start, &p, &mut parts, &mut buttons, cx),
        }
        let title = if uninstall { format!("{name}: remove") } else { format!("{name} setup") };
        let page = setup::page(setup::titlebar(&title, &p), parts, buttons, &p);
        drive::end_frame();
        page
    }
}

/// What is to be installed or removed, numbered, before anything is.
fn items_card(items: &[(&str, &str)], p: &Palette) -> AnyElement {
    card(items.iter().enumerate().map(|(i, (title, words))| row(badge(i + 1, State::Waiting, p), title, Some(words), None, p)).collect(), p)
}

impl Installer {
    fn cancel_and_go(&self, go: &'static str, p: &Palette, buttons: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        buttons.push(button("setup-cancel", "Cancel", false, true, p, cx.listener(|v, _, window, cx| v.close(Some(EXIT_CANCELLED), window, cx))));
        buttons.push(button("setup-go", go, true, true, p, cx.listener(|v, _, window, cx| v.go(window, cx))));
    }

    fn close_button(&self, accent: bool, p: &Palette, buttons: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        buttons.push(button("setup-close", "Close", accent, true, p, cx.listener(|v, _, window, cx| v.close(None, window, cx))));
    }

    fn welcome(&self, start: &Start, p: &Palette, parts: &mut Vec<AnyElement>, buttons: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        let version = &start.facts.version;
        if product() == Product::Viewer {
            parts.push(heading(
                "Install remoteman",
                &format!("See and use your other computers from this PC. Version {version}, into {}, for you only: no administrator is needed.", start.ctx.real_dir.display()),
                p,
            ));
            if let Some(installed) = &start.facts.installed {
                let what = if installed.version.is_empty() { "remoteman is installed here already".to_string() } else { format!("remoteman {} is installed here already", installed.version) };
                parts.push(notice_banner(NoticeKind::Info, None, &format!("{what}. It is replaced; your paired computers are kept."), p));
            }
            parts.push(items_card(
                &[
                    ("remoteman", "The app, with what it needs beside it: FFmpeg's video decoder. Nothing else on this PC is changed."),
                    ("Start", "A shortcut, remoteman, in your Start menu."),
                ],
                p,
            ));
            parts.push(caption("Settings > Apps > remoteman removes it again.", p));
            self.cancel_and_go("Install", p, buttons, cx);
            return;
        }
        parts.push(heading("Install remoteman host", &format!("It lets your paired devices see and control this PC. Version {version}, into {}.", start.ctx.real_dir.display()), p));
        if let Some(installed) = &start.facts.installed {
            let what = match (installed.version.as_str(), installed.inno) {
                ("", _) => "remoteman host is installed here already".to_string(),
                (v, true) => format!("remoteman host {v} is installed here already, by its earlier installer"),
                (v, false) => format!("remoteman host {v} is installed here already"),
            };
            parts.push(notice_banner(NoticeKind::Info, None, &format!("{what}. It is replaced; this PC's key and the paired devices are kept."), p));
        }
        let mut items = vec![
            ("The host", "A service that starts with Windows, so a paired device can reach this PC from the sign-in screen on."),
            ("Display driver", "remoteman's own: a monitor for each device, at its size and refresh rate. Signed by remoteman's publisher, which Windows is told to trust for it; a build that isn't signed is signed on this PC, with a certificate made here whose private key is deleted at once."),
            ("Firewall rule", "Lets paired devices reach the host on UDP port 7791."),
        ];
        if start.facts.has_app {
            items.push(("Remoteman Host", "The app in the notification area, for pairing devices and its settings. It starts when you sign in."));
        }
        parts.push(items_card(&items, p));
        if self.steam_installable {
            parts.push(check_box(
                "setup-steam",
                "Install Steam's speakers and microphone (from your Steam folder)",
                self.install_steam,
                p,
                cx.listener(|v, _, _, cx| {
                    v.install_steam = !v.install_steam;
                    cx.notify();
                }),
            ));
            parts.push(caption("A device's microphone is played into Steam Streaming Microphone, and the PC's own speakers go quiet while a device listens through Steam Streaming Speakers. They are Valve's signed drivers, taken from Steam's own drivers.exe; remoteman doesn't carry them, and they stay if remoteman is removed.", p));
        }
        parts.push(caption("Settings > Apps > remoteman host removes all of it again.", p));
        self.cancel_and_go("Install", p, buttons, cx);
    }

    fn confirm(&self, start: &Start, p: &Palette, parts: &mut Vec<AnyElement>, buttons: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        let name = product().name();
        let Some(installed) = &start.facts.installed else {
            parts.push(heading(&format!("{name} isn't installed"), &format!("Nothing of it was found on this PC ({} isn't there).", start.ctx.real_dir.display()), p));
            self.close_button(true, p, buttons, cx);
            return;
        };
        let version = if installed.version.is_empty() { String::new() } else { format!(" {}", installed.version) };
        if product() == Product::Viewer {
            parts.push(heading("Remove remoteman?", &format!("remoteman{version}, in {}:", start.ctx.real_dir.display()), p));
            parts.push(items_card(&[("The app", "Its folder, deleted."), ("Start and Settings > Apps", "Its shortcut and its entry.")], p));
            parts.push(caption("Your paired computers and settings stay (in your AppData\\Roaming\\remoteman), for when it is installed again.", p));
            self.cancel_and_go("Remove", p, buttons, cx);
            return;
        }
        parts.push(heading("Remove remoteman host?", &format!("remoteman host{version}, in {}. Everything its installer set up is taken away:", start.ctx.real_dir.display()), p));
        let mut items = vec![
            ("The host and its service", "Paired devices can no longer reach this PC."),
            ("Display driver", "With what Windows was told to trust for it."),
            ("Firewall rule", "For UDP port 7791."),
        ];
        if start.facts.app_installed {
            items.push(("Remoteman Host", "With its start at sign-in and its shortcut in Start."));
        }
        items.push(("This PC's key and the paired devices", "Each device has to pair again after a new install."));
        parts.push(items_card(&items, p));
        self.cancel_and_go("Remove", p, buttons, cx);
    }

    fn done(&self, start: &Start, p: &Palette, parts: &mut Vec<AnyElement>, buttons: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        let open_app = |label: &str, buttons: &mut Vec<AnyElement>, cx: &mut Context<Self>| {
            buttons.push(button("setup-open", label, true, true, p, cx.listener(|v, _, window, cx| v.close(Some(EXIT_OPEN_APP), window, cx))));
        };
        if start.ctx.mode == Mode::Uninstall {
            let later = self.outcome.as_ref().map(|o| o.at_restart).unwrap_or(0);
            let words = match (later, product()) {
                (0, Product::Viewer) => "Nothing of it is left but your paired computers and settings.".to_string(),
                (0, _) => "Nothing of it is left on this PC.".to_string(),
                _ => format!("{later} of its files go when Windows restarts; nothing else of it is left."),
            };
            parts.push(heading(&format!("{} is removed", product().name()), &words, p));
            parts.push(self.steps(start, p));
            self.close_button(true, p, buttons, cx);
        } else if product() == Product::Viewer {
            parts.push(heading("remoteman is installed", "Open it now, or later from Start. On another computer, install remoteman host, and pair this PC with it.", p));
            parts.push(self.steps(start, p));
            self.close_button(false, p, buttons, cx);
            open_app("Open remoteman", buttons, cx);
        } else {
            let words = if start.facts.has_app {
                "The host is running and starts with Windows. Pair a device in Remoteman Host: on the device, choose Pair a computer and pick this PC."
            } else {
                "The host is running and starts with Windows. On a device, choose Pair a computer and pick this PC."
            };
            parts.push(heading("remoteman host is installed", words, p));
            parts.push(self.steps(start, p));
            if start.facts.has_app {
                self.close_button(false, p, buttons, cx);
                open_app("Open Remoteman Host", buttons, cx);
            } else {
                self.close_button(true, p, buttons, cx);
            }
        }
        if start.ctx.dry_run {
            parts.push(caption(&format!("Dry run: nothing was changed. What would have been done is in {}.", log::path().display()), p));
        }
    }

    fn failed(&self, start: &Start, p: &Palette, parts: &mut Vec<AnyElement>, buttons: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        let uninstall = start.ctx.mode == Mode::Uninstall;
        let outcome = self.outcome.as_ref();
        let name = product().name();
        let (title, reason) = match outcome.and_then(|o| o.failed.as_ref()) {
            Some((id, reason)) => (start.plan.iter().find(|s| s.id == *id).map(|s| s.title.clone()).unwrap_or_default(), reason.clone()),
            None => ("The steps".to_string(), "they ended without saying how".to_string()),
        };
        let log = outcome.map(|o| o.log.clone()).unwrap_or_else(log::path);
        let done = |id: StepId| self.rows.iter().zip(&start.plan).any(|(r, s)| s.id == id && r.state == State::Done);
        let next = if uninstall {
            format!("Settings > Apps > {name} tries again.")
        } else if done(StepId::Register) || start.facts.installed.is_some() {
            format!("What was installed so far can be removed in Settings > Apps > {name}.")
        } else if outcome.and_then(|o| o.failed.as_ref()).is_some_and(|(id, _)| *id == StepId::Register) {
            format!("{} may be left on this PC; installing again replaces it.", start.ctx.real_dir.display())
        } else {
            "Nothing was installed.".to_string()
        };
        setup::failure(
            &if uninstall { format!("{name} couldn't be removed") } else { format!("{name} couldn't be installed") },
            "It stopped at the step that failed; nothing after it was done.",
            &format!("{title}: failed"),
            &reason,
            &format!("What happened is in {}. {next}", log.display()),
            self.steps(start, p),
            p,
            parts,
        );
        buttons.push(button("setup-log", "Open the log", false, true, p, cx.listener(|v, _, _, _| v.open_log())));
        self.close_button(true, p, buttons, cx);
    }

    /// The steps, each with how it stands.
    fn steps(&self, start: &Start, p: &Palette) -> AnyElement {
        setup::steps_card(start.plan.iter().map(|s| (s.title.as_str(), s.caption.as_str())), &self.rows, p)
    }
}
