//! The application: what lives while the app runs, whether or not its window is shown. It keeps
//! the host's last answer (asked once a second on another thread, bridge.rs), the icon in the
//! notification area with its tooltip and menu (tray.rs), the notifications, and the pairing
//! question; the window (window.rs draws it) is hidden when it is closed and shown again when it
//! is wanted. Closing the window keeps the icon; only Quit ends the app, and the host runs on
//! either way.
//!
//! GPUI ends an app whose last window closes, so the window is never closed: it hides.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use gpui::{
    AppContext, ClickEvent, Context, Entity, TitlebarOptions, Window, WindowBounds, WindowOptions, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remoteman_ui::text_input::{self, TextInput};
use remoteman_host_ui::{Do, Look, Permit, look_of};
use remoteman_ui::{CustomThemeColors, Palette, ThemeFlavor, drive, window_placement};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindow};

use crate::bridge::{self, Answer, Job};
use crate::host::{self, Device, Pending, Status, Unreached};
use crate::system::{self, Icons};
use crate::tray::{self, Item};

const TITLE: &str = "Remoteman Host";
const SIZE: (f32, f32) = (900.0, 680.0);
const MIN_SIZE: (f32, f32) = (640.0, 480.0);

pub use remoteman_host_ui::Page;

/// Where the window's look is kept: `%LOCALAPPDATA%\remoteman`.
fn look_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("remoteman")
}

/// How the app was started.
pub struct Start {
    pub port: u16,
    pub page: Page,
    /// The icon only, as at sign-in: no window until it is wanted.
    pub background: bool,
    pub theme: ThemeFlavor,
    /// The host's first answer, asked before anything is shown.
    pub status: Result<Status, Unreached>,
}

/// What reaches the app from outside its window: the host's answers, another start, the icon.
pub enum Event {
    Host(Answer),
    /// Show the window, at this page.
    Open(Option<Page>),
    /// An item of the icon's menu, by its key.
    Menu(&'static str),
}

/// What the owner does in the window.
#[derive(Clone)]
pub enum AppMessage {
    Page(Page),
    /// Words for the host, as they are.
    Tell(String),
    Share(bool),
    Clipboard(bool),
    Files(bool),
    LockOnLeave(bool),
    Speakers(bool),
    Gpu(String),
    /// What a second device that connects does: the choice's index (0 takes over, 1 watches,
    /// 2 controls too).
    SecondDevice(usize),
    Notify(bool),
    /// The switch "Ask for a code from an authenticator app".
    SecondFactor(bool),
    SecondFactorConfirm,
    /// The pairing question: the codes match (true), or refused.
    Answer(bool),
    NewsClosed,
    SendFile,
    /// Revoke… on a device: its dialog.
    Revoke(Device),
    Revoked(bool),
    /// Install, on the update's notice.
    Install,
    /// The answer to installing while a device is connected.
    Installed(bool),
}

/// What the owner needs to put into an authenticator app (the code typed to confirm it is in
/// `HostApp::code`).
#[derive(Clone, PartialEq)]
pub struct SecondFactorSetup {
    /// The key in groups of four, for typing in (no QR code: the app has no encoder for one).
    pub grouped: String,
    /// The `otpauth://` link; some apps open it from the clipboard.
    pub uri: String,
}

pub struct HostApp {
    pub(crate) port: u16,
    pub(crate) status: Result<Status, Unreached>,
    pub(crate) page: Page,
    /// A line at the bottom of the window.
    pub(crate) news: Option<String>,
    /// The device whose pairing question is showing.
    pub(crate) asking: Option<Pending>,
    /// The second factor being turned on: the secret to put into an authenticator app (it is on
    /// only after the host has had a right code from it, typed into `code`).
    pub(crate) second_factor: Option<SecondFactorSetup>,
    pub(crate) code: Entity<TextInput>,
    pub(crate) relay_dialog: crate::relay_dialog::RelayDialog,
    /// The device whose Revoke… dialog is showing.
    pub(crate) revoking: Option<Device>,
    /// The update whose "a device is connected" question is showing, and the device's name.
    pub(crate) installing: Option<(String, String)>,
    /// The fingerprint of the device asked about last, so it is asked once.
    asked: Option<String>,
    /// How many files the device had answered for when last seen.
    answered: Option<u64>,
    /// The number of the newest host report about a device seen so far (none before the first
    /// answer: what happened before the app started is not announced).
    seen_notice: Option<u64>,
    /// The update last told of in a notification (the newer version, or the one updated to).
    told_update: Option<String>,
    jobs: Sender<Job>,
    icons: Icons,
    /// The theme asked for at the start (`--theme`): it stands over the one chosen.
    theme: ThemeFlavor,
    /// The look chosen on the About page.
    pub(crate) look: Look,
    /// The drop-down that is open, by its id.
    pub(crate) open_menu: Option<String>,
    hwnd: isize,
    /// Whether the window is on screen, and whether it ever was (a window opened hidden is first
    /// shown by GPUI, which puts it where it was meant to be).
    shown: bool,
    shown_once: bool,
}

/// Runs the app until Quit.
pub fn run(start: Start) {
    gpui_platform::application().run(move |cx| {
        text_input::bind_keys(cx);
        let (events, inbox) = mpsc::channel::<Event>();
        let size = gpui::size(px(SIZE.0), px(SIZE.1));
        let (display_id, bounds) = window_placement::centered_window_bounds(size, cx);
        let background = start.background;
        let look = Look::load(&look_dir());
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some(TITLE.into()), appears_transparent: true, traffic_light_position: None }),
                window_background: look_of(look).1.window_background(),
                display_id,
                show: !background,
                focus: !background,
                window_min_size: Some(gpui::size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title(TITLE);
                if !background {
                    window_placement::place_window_centered_on_cursor_monitor(window, SIZE.0, SIZE.1);
                }
                let view = cx.new(|cx| HostApp::new(start, events, window, cx));
                // Closing hides the window; the app lives on with its icon.
                let closing = view.clone();
                window.on_window_should_close(cx, move |window, cx| {
                    closing.update(cx, |app, cx| {
                        app.hide();
                        cx.notify();
                    });
                    let _ = window;
                    false
                });
                drive::attach(&view, window, cx);
                // What the host, the icon and other starts send, every 50 ms.
                let app = view.clone();
                window
                    .spawn(cx, async move |cx| {
                        loop {
                            cx.background_executor().timer(Duration::from_millis(50)).await;
                            let got: Vec<Event> = inbox.try_iter().collect();
                            if got.is_empty() {
                                continue;
                            }
                            let done = cx.update(|window, cx| {
                                app.update(cx, |app, cx| {
                                    for event in got {
                                        app.event(event, window, cx);
                                    }
                                    app.sync_tray();
                                    cx.notify();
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
            match opened.await {
                Ok(window) => {
                    let _ = window.update(cx, |app, window, cx| {
                        app.hwnd = hwnd_of(window);
                        if !background {
                            app.show(None, window, cx);
                        }
                    });
                }
                Err(e) => {
                    crate::log::say(&format!("the window couldn't open: {e}"));
                    cx.update(|cx| cx.quit());
                    return;
                }
            }
            crate::log::say(&format!("started{}", if background { " in the background" } else { "" }));
        })
        .detach();
    });
}

fn hwnd_of(window: &Window) -> isize {
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

impl HostApp {
    fn new(start: Start, events: Sender<Event>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let jobs = bridge::start(start.port, events.clone());
        let icons = system::icons();
        tray::start(&icons.paused, "remoteman", events);
        let code = cx.new(|cx| TextInput::new("123456", cx).max_chars(6));
        cx.subscribe(&code, |_, _, _: &text_input::Changed, cx| cx.notify()).detach();
        cx.observe_window_appearance(window, |_, _, cx| cx.notify()).detach();
        let mut app = HostApp {
            port: start.port,
            status: Err(Unreached::NoHost),
            page: start.page,
            news: None,
            asking: None,
            second_factor: None,
            code,
            relay_dialog: crate::relay_dialog::RelayDialog::new(cx),
            revoking: None,
            installing: None,
            asked: None,
            answered: None,
            seen_notice: None,
            told_update: None,
            jobs,
            icons,
            theme: start.theme,
            look: Look::load(&look_dir()),
            open_menu: None,
            hwnd: 0,
            shown: false,
            shown_once: false,
        };
        app.take(start.status, window, cx);
        app.sync_tray();
        app
    }

    pub(crate) fn palette(&self, window: &Window) -> Palette {
        let (theme, backdrop, accent) = look_of(self.look);
        Palette::build(if self.theme == ThemeFlavor::System { theme } else { self.theme }, accent, backdrop, &CustomThemeColors::default(), window.appearance())
    }

    /// What the owner did in the window's shared parts, in this app's terms.
    pub(crate) fn act(&mut self, what: Do, window: &mut Window, cx: &mut Context<Self>) {
        let message = match what {
            Do::Page(page) => AppMessage::Page(page),
            Do::NewsClosed => AppMessage::NewsClosed,
            Do::Menu(open) => {
                self.open_menu = open;
                cx.notify();
                return;
            }
            Do::Look(look) => {
                self.look = look;
                if let Err(e) = look.save(&look_dir()) {
                    crate::log::say(&format!("the look couldn't be kept: {e}"));
                }
                window.set_background_appearance(look_of(look).1.window_background());
                cx.notify();
                return;
            }
            Do::Share(on) => AppMessage::Share(on),
            Do::Pair(on) => AppMessage::Tell(if on { "pair on" } else { "pair off" }.into()),
            Do::Disconnect => AppMessage::Tell("drop".into()),
            Do::SendFile => AppMessage::SendFile,
            Do::Revoke(fingerprint) => match self.status.as_ref().ok().and_then(|s| s.devices.iter().find(|d| d.fingerprint == fingerprint)) {
                Some(device) => AppMessage::Revoke(device.clone()),
                None => return,
            },
            Do::Revoked(yes) => AppMessage::Revoked(yes),
            Do::Answer(yes) => AppMessage::Answer(yes),
            Do::Install => AppMessage::Install,
            Do::Installed(yes) => AppMessage::Installed(yes),
            Do::CheckUpdates => AppMessage::Tell("update check".into()),
            Do::AutoUpdate(on) => AppMessage::Tell(format!("set updates {}", if on { "install" } else { "check" })),
            Do::Clipboard(on) => AppMessage::Clipboard(on),
            Do::Files(on) => AppMessage::Files(on),
            Do::SecondDevice(i) => AppMessage::SecondDevice(i),
            Do::LockOnLeave(on) => AppMessage::LockOnLeave(on),
            Do::Speakers(on) => AppMessage::Speakers(on),
            Do::Notify(on) => AppMessage::Notify(on),
            Do::CopyFingerprint => {
                if let Ok(s) = &self.status {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(s.fingerprint.clone()));
                    self.news = Some("Host key fingerprint copied.".into());
                    cx.notify();
                }
                return;
            }
            Do::EditRelay => {
                let info = self.status.as_ref().map(|s| s.relay.clone()).unwrap_or_default();
                self.relay_dialog.open_with(&info, cx);
                cx.notify();
                return;
            }
            Do::ClearRelay => AppMessage::Tell("clear relay".into()),
            Do::Permit(fingerprint, permit, on) => {
                let on = if on { "on" } else { "off" };
                AppMessage::Tell(match permit {
                    Permit::ViewOnly => format!("device {fingerprint} view-only {on}"),
                    other => format!("device {fingerprint} allow {} {on}", other.word()),
                })
            }
        };
        self.update(message, window, cx);
    }

    /// This PC's name as devices are told it.
    pub(crate) fn pc(&self) -> String {
        match &self.status {
            Ok(s) if !s.name.is_empty() => s.name.clone(),
            _ => system::computer_name(),
        }
    }

    pub(crate) fn save_relay(&mut self, cx: &mut Context<Self>) {
        let cmd = self.relay_dialog.save_command(cx);
        self.relay_dialog.open = false;
        self.tell(cmd);
        cx.notify();
    }

    fn tell(&self, words: impl Into<String>) {
        let words = words.into();
        crate::log::say(&format!("telling the host: {words}"));
        let _ = self.jobs.send(Job::Tell(words));
    }

    /// The window on screen, in front, at `page`.
    fn show(&mut self, page: Option<Page>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = page {
            self.page = page;
        }
        if self.shown_once && self.hwnd != 0 {
            // SAFETY: plain call on our own window.
            unsafe {
                let _ = ShowWindow(HWND(self.hwnd as *mut _), SW_SHOW);
            }
        }
        window.activate_window();
        if !self.shown {
            crate::log::say("window: open");
        }
        self.shown = true;
        self.shown_once = true;
        cx.notify();
    }

    /// The window off screen; what only the window held (an open Revoke… or install question)
    /// goes with it. The pairing question stays: it is asked again in the next window.
    fn hide(&mut self) {
        if self.hwnd != 0 {
            // SAFETY: plain call on our own window.
            unsafe {
                let _ = ShowWindow(HWND(self.hwnd as *mut _), SW_HIDE);
            }
        }
        self.revoking = None;
        self.installing = None;
        if self.shown {
            crate::log::say("window: closed (the icon stays)");
        }
        self.shown = false;
    }

    /// The host answered one of the `second-factor` words.
    fn second_factor_told(&mut self, words: &str, said: Result<String, Unreached>, cx: &mut Context<Self>) {
        let Ok(said) = said else {
            self.news = Some("The host isn't running, so nothing was changed.".into());
            return;
        };
        if words.starts_with("second-factor on") {
            // JSON with the secret, or a sentence saying why not.
            match serde_json::from_str::<serde_json::Value>(&said) {
                Ok(v) if v.get("secret").is_some() => {
                    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
                    self.second_factor = Some(SecondFactorSetup { grouped: s("grouped"), uri: s("uri") });
                    self.code.update(cx, |c, cx| c.set_text("", cx));
                }
                _ => self.news = Some(said),
            }
        } else if words.starts_with("second-factor confirm") {
            if said.starts_with("ok") {
                self.second_factor = None;
                self.news = Some("Devices are asked for a code from the authenticator app from now on.".into());
            } else {
                self.news = Some("That code didn't work. Check the code in the app and try again.".into());
            }
        } else if words == "second-factor forget" && said.starts_with("ok") {
            self.news = Some("Every device will be asked for a code again.".into());
        } else if !said.starts_with("ok") {
            self.news = Some(said);
        }
    }

    /// A new answer to `status`: what it means beyond what is shown.
    fn take(&mut self, status: Result<Status, Unreached>, window: &mut Window, cx: &mut Context<Self>) {
        if status.is_ok() != self.status.is_ok() || matches!((&status, &self.status), (Err(a), Err(b)) if a != b) {
            crate::log::say(match &status {
                Ok(_) => "the host answers",
                Err(Unreached::NoHost) => "no host answers",
                Err(Unreached::Refused) => "the host's pipe refused this user",
            });
        }
        let pc = match &status {
            Ok(s) if !s.name.is_empty() => s.name.clone(),
            _ => system::computer_name(),
        };
        if let Ok(s) = &status {
            // The device answered for a file sent to it.
            if self.answered.is_some_and(|before| s.answered > before) {
                let (head, text) = if s.sent_ok {
                    ("The device has the file", format!("The device has the file: {}", s.said))
                } else {
                    ("The file didn't reach the device", format!("The file didn't reach the device: {}", s.said))
                };
                self.news = Some(text);
                notify(head, &s.said);
            }
            self.answered = Some(s.answered);
        }
        // What the host reported about devices since the last answer (not what happened before
        // the app started): a device connected, was refused, or was paired. Said when the owner
        // wants to be told.
        if let Ok(s) = &status {
            let newest = s.notices.iter().map(|n| n.seq).max();
            if let Some(mut seen) = self.seen_notice {
                // The numbers start again when the host does.
                if newest.unwrap_or(0) < seen {
                    seen = 0;
                }
                for n in s.notices.iter().filter(|n| n.seq > seen) {
                    if s.notify {
                        let text = match n.event.as_str() {
                            "connected" if n.joined => format!("{} joined the session on {pc}.", n.name),
                            "connected" => match s.client.as_ref().filter(|c| c.name == n.name) {
                                Some(c) => format!("It has {} on {pc}.", host::placement_phrase(&c.placement)),
                                None => format!("{} is now connected to {pc}.", n.name),
                            },
                            "refused" if n.reason.is_empty() => format!("{} tried to connect to {pc} and was turned away.", n.name),
                            "refused" => format!("{} tried to connect to {pc}: {}", n.name, n.reason),
                            _ => format!("{} can now connect to {pc}.", n.name),
                        };
                        notify(&n.words(), &text);
                    }
                }
            }
            self.seen_notice = Some(newest.unwrap_or(0));
        }
        // A newer host, once a run of the app (it installs itself where the owner said so, and
        // says so when it has); and the update, once it has installed.
        if let Some(u) = status.as_ref().ok().and_then(|s| s.update.as_ref()) {
            let news = match (u.state.as_str(), &u.newer) {
                ("available", Some(newer)) if u.mode != "install" && u.can_install => Some((newer.clone(), format!("remoteman host {newer} is available"), "Install it in Remoteman Host, on its Sharing page.".to_string())),
                ("updated", _) => Some((u.version.clone(), format!("remoteman host is updated to {}", u.version), format!("It was {}.", u.words.trim_start_matches("updated from ")))),
                _ => None,
            };
            if let Some((version, title, text)) = news
                && self.told_update.as_deref() != Some(version.as_str())
            {
                notify(&title, &text);
                self.told_update = Some(version);
            }
        }
        // A device that wants to pair is put to the owner, once.
        let mut open = false;
        match status.as_ref().ok().and_then(|s| s.pending.clone()) {
            Some(p) if self.asked.as_deref() != Some(p.fingerprint.as_str()) => {
                self.asked = Some(p.fingerprint.clone());
                notify(&format!("{} wants to pair", p.name), &format!("Its code should be {}. Answer in Remoteman Host.", host::code(&p.code)));
                crate::log::say(&format!("asking: pair with {}? code {}", p.name, p.code));
                self.asking = Some(p);
                open = true;
            }
            Some(_) => {}
            None => {
                if self.asking.take().is_some() {
                    crate::log::say("the question was taken away: answered elsewhere, or its minute is up");
                }
                self.asked = None;
            }
        }
        self.status = status;
        if open {
            self.show(Some(Page::Devices), window, cx);
        }
    }

    fn event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Host(Answer::Status(status)) => self.take(*status, window, cx),
            Event::Host(Answer::Told { words, said }) => {
                crate::log::say(&format!("told the host: {words} -> {}", match &said {
                    Ok(s) => s.as_str(),
                    Err(Unreached::NoHost) => "(no host)",
                    Err(Unreached::Refused) => "(refused)",
                }));
                if words.starts_with("second-factor ") {
                    self.second_factor_told(&words, said, cx);
                } else if words.starts_with("send ") {
                    self.news = Some(match said {
                        Ok(s) if s == "ok" => "Sending the file".into(),
                        Ok(s) => s,
                        Err(_) => "The host isn't running".into(),
                    });
                } else {
                    match said {
                        Err(Unreached::NoHost) => self.news = Some("The host isn't running, so nothing was changed.".into()),
                        Err(Unreached::Refused) => self.news = Some("The host's pipe refused this user, so nothing was changed.".into()),
                        Ok(s) if s != "ok" => self.news = Some(s),
                        Ok(_) => {}
                    }
                }
            }
            Event::Open(page) => self.show(page, window, cx),
            Event::Menu(key) => {
                crate::log::say(&format!("tray menu: {key}"));
                match key {
                    "send" => self.update(AppMessage::SendFile, window, cx),
                    "drop" => self.tell("drop"),
                    "resume" => self.tell("sharing on"),
                    "pause" => self.tell("sharing off"),
                    "pair" => {
                        self.tell("pair on");
                        self.show(Some(Page::Devices), window, cx);
                    }
                    "settings" => self.show(Some(Page::Sharing), window, cx),
                    "quit" => {
                        crate::log::say("quitting (the host runs on)");
                        tray::remove();
                        crate::log::say("ended");
                        cx.quit();
                    }
                    _ => {}
                }
            }
        }
    }

    /// What the owner did in the window.
    pub(crate) fn update(&mut self, message: AppMessage, _window: &mut Window, cx: &mut Context<Self>) {
        match message {
            AppMessage::Page(page) => self.page = page,
            AppMessage::Tell(words) => self.tell(words),
            // The switches: only a change is told.
            AppMessage::Share(on) => {
                if matches!(&self.status, Ok(s) if s.paused == on) {
                    self.tell(if on { "sharing on" } else { "sharing off" });
                }
            }
            AppMessage::Clipboard(on) => {
                if matches!(&self.status, Ok(s) if s.clipboard != on) {
                    self.tell(format!("allow clipboard {}", if on { "on" } else { "off" }));
                }
            }
            AppMessage::Files(on) => {
                if matches!(&self.status, Ok(s) if s.files != on) {
                    self.tell(format!("allow files {}", if on { "on" } else { "off" }));
                }
            }
            AppMessage::LockOnLeave(on) => {
                if matches!(&self.status, Ok(s) if s.lock_on_leave != on) {
                    self.tell(format!("set lock {}", if on { "on" } else { "off" }));
                }
            }
            AppMessage::SecondDevice(i) if i < 3 => {
                let word = ["take-over", "watch", "control"][i];
                if matches!(&self.status, Ok(s) if s.second_device != word.replace('-', "_")) {
                    self.tell(format!("set second-device {word}"));
                }
            }
            AppMessage::SecondDevice(_) => {}
            AppMessage::Speakers(on) => {
                if matches!(&self.status, Ok(s) if s.speakers_follow != on) {
                    self.tell(format!("set speakers {}", if on { "on" } else { "off" }));
                }
            }
            AppMessage::Gpu(choice) => {
                if matches!(&self.status, Ok(s) if !s.gpu.eq_ignore_ascii_case(&choice)) {
                    self.tell(format!("set gpu {choice}"));
                }
            }
            AppMessage::Notify(on) => {
                if matches!(&self.status, Ok(s) if s.notify != on) {
                    self.tell(format!("set notify {}", if on { "on" } else { "off" }));
                }
            }
            AppMessage::SecondFactor(on) => {
                let is_on = matches!(&self.status, Ok(s) if s.second_factor.is_some());
                if on && !is_on && self.second_factor.is_none() {
                    self.tell("second-factor on json");
                } else if !on && (is_on || self.second_factor.is_some()) {
                    self.second_factor = None;
                    self.tell("second-factor off");
                }
            }
            AppMessage::SecondFactorConfirm => {
                if self.second_factor.is_some() {
                    let code = self.code.read(cx).text().trim().to_string();
                    self.tell(format!("second-factor confirm {code}"));
                }
            }
            AppMessage::Answer(accept) => {
                // Taken away (answered elsewhere, or its minute is up): nothing to say.
                if let Some(p) = self.asking.take() {
                    self.tell(if accept { "pair accept" } else { "pair decline" });
                    if accept {
                        self.news = Some(format!("{} was paired. Pairing has closed.", p.name));
                    }
                }
            }
            AppMessage::NewsClosed => self.news = None,
            AppMessage::SendFile => {
                let jobs = self.jobs.clone();
                let owner = if self.shown { self.hwnd } else { 0 };
                system::pick_file(owner, move |path| {
                    let _ = jobs.send(Job::Tell(format!("send {path}")));
                });
            }
            AppMessage::Revoke(device) => self.revoking = Some(device),
            AppMessage::Revoked(yes) => {
                if let Some(device) = self.revoking.take()
                    && yes
                {
                    self.tell(format!("revoke {}", device.fingerprint));
                }
            }
            // One click, unless a device is connected: installing lets it go, so the owner is
            // asked first, and the host is told to install anyway.
            AppMessage::Install => {
                let Ok(s) = &self.status else { return };
                let newer = s.update.as_ref().and_then(|u| u.newer.clone()).unwrap_or_default();
                let device = s.client.as_ref().map(|c| c.name.clone()).or_else(|| s.devices.iter().find(|d| d.connected).map(|d| d.name.clone()));
                match device {
                    Some(name) => self.installing = Some((newer, name)),
                    None => self.tell("update install"),
                }
            }
            AppMessage::Installed(yes) => {
                if self.installing.take().is_some() && yes {
                    self.tell("update install anyway");
                }
            }
        }
        cx.notify();
    }

    /// A button's handler that does `message`.
    pub(crate) fn on(cx: &Context<Self>, message: AppMessage) -> impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |app, _: &ClickEvent, window, cx| app.update(message.clone(), window, cx))
    }

    /// A switch's handler: `message` with what it was switched to.
    pub(crate) fn on_switch(cx: &Context<Self>, message: fn(bool) -> AppMessage) -> impl Fn(bool, &mut Window, &mut gpui::App) + 'static {
        let app = cx.entity().downgrade();
        move |on, window, cx| {
            let _ = app.update(cx, |app, cx| app.update(message(on), window, cx));
        }
    }

    /// The icon's picture, tooltip and menu, as things stand.
    pub(crate) fn sync_tray(&self) {
        let (icon, tip) = self.tray();
        tray::set(icon, &tip);
        tray::set_menu(self.menu());
    }

    /// The icon's menu: what the state is called and a line or two, then what can be done.
    fn menu(&self) -> Vec<Item> {
        let mut items = Vec::new();
        let item = |key: &'static str, text: &str| Item::Action { key, text: text.to_string() };
        match &self.status {
            Err(why) => {
                items.push(Item::Line(menu_text("Sharing couldn't start")));
                items.push(Item::Line(menu_text(if *why == Unreached::Refused { "The host's pipe refused this user." } else { "The host isn't running." })));
            }
            Ok(s) => {
                let (title, lines) = s.words(&self.pc());
                items.push(Item::Line(menu_text(&title)));
                for l in &lines {
                    items.push(Item::Line(menu_text(l)));
                }
                items.push(Item::Separator);
                if s.client.is_some() {
                    if s.files {
                        items.push(item("send", "Send a file to the device…"));
                    }
                    items.push(item("drop", "Disconnect"));
                }
                items.push(if s.paused { item("resume", "Resume sharing") } else { item("pause", "Pause sharing") });
                if !s.paused {
                    items.push(item("pair", "Pair a device…"));
                }
            }
        }
        items.push(item("settings", "Settings…"));
        items.push(Item::Separator);
        items.push(item("quit", "Quit remoteman"));
        items
    }

    /// Which icon, and what its tooltip says.
    fn tray(&self) -> (&str, String) {
        match &self.status {
            Err(Unreached::NoHost) => (&self.icons.paused, "remoteman: the host isn't running".into()),
            Err(Unreached::Refused) => (&self.icons.paused, "remoteman: the host's pipe refused this user".into()),
            Ok(s) => {
                let (title, lines) = s.words(&self.pc());
                let icon = if s.paused {
                    &self.icons.paused
                } else if s.client.is_some() {
                    &self.icons.connected
                } else {
                    &self.icons.sharing
                };
                (icon, tooltip(&format!("remoteman: {title}\n{}", lines.join("\n"))))
            }
        }
    }
}

fn notify(title: &str, text: &str) {
    crate::log::say(&format!("notified: {title}: {text}"));
    tray::notify(title, text);
}

/// A tooltip Windows takes: at most 127 UTF-16 units, no control characters but line breaks.
fn tooltip(text: &str) -> String {
    let mut out = String::new();
    let mut units = 0;
    for c in text.chars().filter(|c| *c == '\n' || !c.is_control()) {
        units += c.len_utf16();
        if units > 127 {
            break;
        }
        out.push(c);
    }
    out
}

/// A menu item's words, without control characters, and an ampersand shown as itself (Windows'
/// menus take a single one as the next letter's underline).
fn menu_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect::<String>().replace('&', "&&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltips_fit() {
        let long = format!("remoteman: A device is connected\n{}", "x".repeat(300));
        assert_eq!(tooltip(&long).encode_utf16().count(), 127);
        assert_eq!(tooltip("a\u{0}b\nc"), "ab\nc");
        // A character outside the basic plane is not cut in half.
        let emoji = "😀".repeat(70);
        assert_eq!(tooltip(&emoji).encode_utf16().count(), 126);
    }

    #[test]
    fn menu_words() {
        assert_eq!(menu_text("Tom & Jerry\t"), "Tom && Jerry");
    }

    #[test]
    fn pages_by_tag() {
        for page in [Page::Sharing, Page::Devices, Page::About] {
            assert_eq!(Page::from_tag(page.tag()), Some(page));
        }
        assert_eq!(Page::from_tag("nope"), None);
    }
}
