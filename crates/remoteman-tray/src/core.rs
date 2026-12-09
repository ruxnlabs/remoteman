//! The app apart from its window: the host's last answer (asked once a second on a thread of its
//! own), the icon in the top bar, the notifications, the pairing question and the dialogs. The
//! window (window.rs) only draws this and hands back what its owner did, as an `Action`.
//!
//! GPUI ends its loop when the last window closes, and has no way to hide one on Wayland, so the
//! window is opened anew each time it is wanted (main.rs) and everything that must outlive it is
//! here. Closing the window leaves the icon and the sharing as they are.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use remoteman_update::appimage::{self, Updater};
use remoteman_update::{LINUX_HOST, Mode};

use crate::host::{self, Device, Pending, State, Update};
use crate::notify::Notifier;
use crate::system::{self, say, say_err};
use crate::tray;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Sharing,
    Devices,
    About,
}

impl Page {
    pub fn tag(self) -> &'static str {
        match self {
            Page::Sharing => "sharing",
            Page::Devices => "devices",
            Page::About => "about",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Page> {
        match tag {
            "sharing" => Some(Page::Sharing),
            "devices" => Some(Page::Devices),
            "about" => Some(Page::About),
            _ => None,
        }
    }
}

/// The whole-computer host, as this AppImage can offer it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whole {
    /// Nothing to offer: not run from an AppImage, or installed and up to date.
    Hidden,
    /// Not installed: Install for the Whole Computer…
    Offer,
    /// Installed from an older AppImage (its version, if it said one): Update…
    Outdated(Option<String>),
    /// Not installed, and it couldn't be: this computer's login manager, in words.
    Unsupported(String),
}

impl Whole {
    fn now() -> Whole {
        if system::appimage().is_none() {
            return Whole::Hidden;
        }
        if system::installed_older() {
            return Whole::Outdated(system::installed_version());
        }
        if system::installed() {
            return Whole::Hidden;
        }
        match system::unsupported_login_manager() {
            Some(manager) => Whole::Unsupported(manager),
            None => Whole::Offer,
        }
    }
}

/// A dialog over the window. The pairing question is apart (`Core::asking`): it outlives the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Dialog {
    Revoke(Device),
    /// Installing an update while `device` is connected.
    InstallUpdate { newer: String, device: String },
    /// Install (or update) the whole-computer host?
    Whole,
    /// How installing the whole-computer host went.
    WholeDone { title: String, body: String },
}

/// Everything the window shows.
#[derive(Clone)]
pub struct Core {
    /// Counts changes, for the window to know when to draw again.
    pub changes: u64,
    /// This computer's name.
    pub name: String,
    /// The host's last answer; `None` before the first.
    pub state: Option<State>,
    pub update: Option<Update>,
    pub page: Page,
    /// A line in the window's corner.
    pub news: Option<String>,
    /// The device whose pairing question is showing.
    pub asking: Option<Pending>,
    pub dialog: Option<Dialog>,
    pub autostart: bool,
    pub notify: bool,
    pub whole: Whole,
    /// pkexec is installing the whole-computer host.
    pub whole_busy: bool,
    /// A window is open (or asked for), and it should come to the front.
    pub window_open: bool,
    pub raise: bool,
    /// The app is ending.
    pub quit: bool,
    /// There is an icon in the top bar (without one, the window is all there is).
    pub has_icon: bool,
    /// This AppImage's own updates, where it was opened from an AppImage (not the
    /// whole-computer host's copy, whose updates are `update`).
    pub own: Option<appimage::Status>,
    /// An update of this AppImage is in place, and the sharing service still runs the old
    /// version: it restarts once no device is connected.
    pub service_behind: bool,
}

/// What the window, the icon, a notification or another start ask for.
#[derive(Clone, Debug)]
pub enum Action {
    /// The window, at this page (or as it was).
    Open(Option<Page>),
    Page(Page),
    /// Words for the host, as they are.
    Tell(String),
    Share(bool),
    Pair,
    SendFile,
    Quit,
    /// The pairing question: pair (true) or refuse.
    Answer(bool),
    Revoke(Device),
    Revoked(bool),
    /// Install, on the update's notice.
    Install,
    /// This AppImage's own updates: look now, install now, install by themselves or not, and
    /// restart into the version put in place.
    OwnCheck,
    OwnInstall,
    OwnAuto(bool),
    OwnRestart,
    Installed(bool),
    /// Install for the Whole Computer… (or Update…), and the answer to its question.
    Whole,
    WholeYes(bool),
    CloseDialog,
    NewsClosed,
    Autostart(bool),
    Notify(bool),
    /// The window closed.
    WindowClosed,
}

/// What the main thread is asked: open a window, or end.
pub enum MainAsk {
    Open,
    Quit,
}

enum Job {
    Tell(String),
    Share(bool),
    /// This AppImage's updates changed.
    Own,
}

/// The controller: the state, and where jobs for the host and asks for the main thread go.
#[derive(Clone)]
pub struct Controller {
    core: Arc<Mutex<Core>>,
    jobs: Sender<Job>,
    main: Sender<MainAsk>,
    notifier: Notifier,
    icon: Arc<Mutex<Option<tray::Handle>>>,
    own: Option<Updater>,
}

/// How often the host is asked how it stands.
const EVERY: Duration = Duration::from_secs(1);

impl Controller {
    /// Starts asking the host, the icon (`background`: as at sign-in, waiting for the top bar) and
    /// the notifications.
    pub fn start(page: Page, background: bool, main: Sender<MainAsk>) -> Controller {
        let core = Core {
            changes: 0,
            name: system::computer_name(),
            state: None,
            update: None,
            page,
            news: None,
            asking: None,
            dialog: None,
            autostart: system::autostart().exists(),
            notify: system::notifies(),
            whole: Whole::now(),
            whole_busy: false,
            window_open: false,
            raise: false,
            quit: false,
            has_icon: false,
            own: None,
            service_behind: false,
        };
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (clicks, clicked) = mpsc::channel::<()>();
        let notifier = Notifier::start(move || {
            let _ = clicks.send(());
        });
        // Opened from an AppImage: it updates itself (or says why it can't).
        let own = system::appimage().map(|_| {
            let jobs = jobs.clone();
            Updater::start(LINUX_HOST, &system::state_dir(), move || {
                let _ = jobs.send(Job::Own);
            })
        });
        let controller = Controller { core: Arc::new(Mutex::new(core)), jobs, main, notifier, icon: Arc::default(), own };

        let for_icon = controller.clone();
        // The name first: a guard in `match`'s head would be held through its arms, which lock
        // the core again.
        let name = controller.core().name.clone();
        match tray::start(name, background, move |action| for_icon.act(action)) {
            Ok(handle) => {
                *controller.icon.lock().unwrap() = Some(handle);
                controller.core().has_icon = true;
            }
            // No place for icons on this desktop: the window is all there is.
            Err(e) => say_err(format_args!("remoteman-tray: no icon in the top bar ({e}); use the window")),
        }

        // Said once at start, since the icon may be all that is shown.
        if matches!(controller.core().whole, Whole::Outdated(_)) {
            controller.notifier.send("outdated", "Update the whole-computer host", "It is older than this app. Open Remoteman Host to update it.");
        }

        let host = controller.clone();
        let spawned = std::thread::Builder::new().name("host".into()).spawn(move || {
            host.own_changed();
            host.refresh();
            let mut next = Instant::now() + EVERY;
            loop {
                match inbox.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(Job::Tell(line)) => host.tell_now(&line),
                    Ok(Job::Own) => host.own_changed(),
                    Ok(Job::Share(on)) => {
                        if on { host::start() } else { host::stop() }
                        // A moment for the host to come up, or to have gone.
                        std::thread::sleep(Duration::from_millis(700));
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                // Read a click on a notification here too: it asks for the window.
                if clicked.try_iter().count() > 0 {
                    host.act(Action::Open(None));
                }
                host.refresh();
                next = Instant::now() + EVERY;
            }
        });
        if let Err(e) = spawned {
            say_err(format_args!("remoteman-tray: couldn't start asking the host ({e})"));
        }
        controller
    }

    pub fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The state as it is now, for drawing.
    pub fn snapshot(&self) -> Core {
        self.core().clone()
    }

    fn changed(core: &mut Core) {
        core.changes = core.changes.wrapping_add(1);
    }

    /// Ask the host for something on its thread, then show what it changed.
    fn tell(&self, line: impl Into<String>) {
        let _ = self.jobs.send(Job::Tell(line.into()));
    }

    /// On the host's thread: ask, and say what came of it.
    fn tell_now(&self, line: &str) {
        let said = host::ask(line);
        say(format_args!("told the host: {line} -> {}", said.as_deref().unwrap_or("(no host)")));
        let news = match (line.starts_with("send "), said.as_deref()) {
            (true, Some("ok")) => Some("Sending the file".to_owned()),
            (_, Some("ok")) => None,
            (_, Some(other)) => Some(other.to_owned()),
            (_, None) => Some("The host isn't running".to_owned()),
        };
        if let Some(news) = news {
            let mut core = self.core();
            core.news = Some(news);
            Self::changed(&mut core);
        }
    }

    /// The window, at `page`: opened, or brought forward if it is open.
    fn open(&self, core: &mut Core, page: Option<Page>) {
        if let Some(page) = page {
            core.page = page;
        }
        if core.window_open {
            core.raise = true;
        } else if !core.quit {
            core.window_open = true;
            let _ = self.main.send(MainAsk::Open);
        }
        Self::changed(core);
    }

    /// What someone asked for.
    pub fn act(&self, action: Action) {
        let mut core = self.core();
        match action {
            Action::Open(page) => self.open(&mut core, page),
            Action::Page(page) => core.page = page,
            Action::Tell(line) => self.tell(line),
            Action::Share(on) => {
                let _ = self.jobs.send(Job::Share(on));
            }
            Action::Pair => {
                self.tell("pair on");
                self.open(&mut core, Some(Page::Devices));
            }
            Action::SendFile => {
                let me = self.clone();
                let _ = std::thread::Builder::new().name("send".into()).spawn(move || me.send_file());
            }
            Action::Quit => {
                say(format_args!("quitting (sharing stops)"));
                host::stop();
                core.quit = true;
                let _ = self.main.send(MainAsk::Quit);
            }
            Action::Answer(pair) => {
                // Taken away (answered elsewhere, or its minute is up): nothing to say.
                if core.asking.take().is_some() {
                    self.tell(if pair { "pair accept" } else { "pair decline" });
                }
            }
            Action::Revoke(device) => core.dialog = Some(Dialog::Revoke(device)),
            Action::Revoked(yes) => {
                if let Some(Dialog::Revoke(device)) = core.dialog.take()
                    && yes
                {
                    self.tell(format!("revoke {}", device.fingerprint));
                }
            }
            // One click, unless a device is connected: installing lets it go, so its owner is
            // asked first, and the host is told to install anyway.
            Action::OwnCheck => {
                if let Some(own) = &self.own {
                    own.check();
                }
            }
            Action::OwnInstall => {
                if let Some(own) = &self.own {
                    own.install();
                }
            }
            Action::OwnAuto(on) => {
                if let Some(own) = &self.own
                    && let Err(e) = own.set_mode(if on { Mode::Install } else { Mode::Check })
                {
                    core.news = Some(format!("The choice couldn't be kept: {e}"));
                }
            }
            Action::OwnRestart => self.restart_into_update(&mut core),
            Action::Install => {
                let newer = core.update.as_ref().and_then(|u| u.newer.clone()).unwrap_or_default();
                let device = match &core.state {
                    Some(State::Sharing { client: Some(c), .. }) => Some(c.name.clone()),
                    Some(State::Sharing { devices, .. }) => devices.iter().find(|d| d.connected).map(|d| d.name.clone()),
                    _ => None,
                };
                match device {
                    Some(device) => core.dialog = Some(Dialog::InstallUpdate { newer, device }),
                    None => self.tell("update install"),
                }
            }
            Action::Installed(yes) => {
                if matches!(core.dialog.take(), Some(Dialog::InstallUpdate { .. })) && yes {
                    self.tell("update install anyway");
                }
            }
            Action::Whole => core.dialog = Some(Dialog::Whole),
            Action::WholeYes(yes) => {
                if matches!(core.dialog, Some(Dialog::Whole)) {
                    core.dialog = None;
                    if yes && !core.whole_busy {
                        core.whole_busy = true;
                        let (me, outdated) = (self.clone(), matches!(core.whole, Whole::Outdated(_)));
                        let _ = std::thread::Builder::new().name("install".into()).spawn(move || me.install_whole(outdated));
                    }
                }
            }
            Action::CloseDialog => core.dialog = None,
            Action::NewsClosed => core.news = None,
            Action::Autostart(on) => match system::set_autostart(on) {
                Ok(()) => core.autostart = on,
                Err(e) => core.news = Some(format!("That couldn't be changed: {e}")),
            },
            Action::Notify(on) => match system::set_notifies(on) {
                Ok(()) => core.notify = on,
                Err(e) => core.news = Some(format!("That couldn't be changed: {e}")),
            },
            // What only the window held goes with it; the pairing question stays, and is asked
            // again in the next window.
            Action::WindowClosed => {
                core.window_open = false;
                core.raise = false;
                core.dialog = None;
            }
        }
        Self::changed(&mut core);
    }

    /// Choose a file with the desktop's chooser, and send it to the device.
    fn send_file(&self) {
        use remoteman_ui::file_chooser::{self, Answer, PathRequest};
        let asked = futures::executor::block_on(file_chooser::ask(None, PathRequest::open_file("Send a File to the Device")));
        match asked {
            Answer::Chosen(paths) => {
                if let Some(path) = paths.first() {
                    self.tell(format!("send {}", path.display()));
                }
            }
            Answer::Failed(why) => {
                let mut core = self.core();
                core.news = Some(why);
                Self::changed(&mut core);
            }
        }
    }

    /// Install the whole-computer host from this AppImage: pkexec asks for the password itself,
    /// and hands the AppImage's own install step (scripts/install-daemon.sh) to root.
    fn install_whole(&self, outdated: bool) {
        let said = match system::appimage() {
            None => Err("This program wasn't started from its AppImage.".to_owned()),
            Some(appimage) => match std::process::Command::new("pkexec").arg(&appimage).arg("install").stderr(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).output() {
                Ok(out) => {
                    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
                    text.push_str(&String::from_utf8_lossy(&out.stderr));
                    if out.status.success() { Ok(text) } else { Err(text) }
                }
                Err(e) => Err(e.to_string()),
            },
        };
        let last = |text: &str| text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned();
        let (title, body) = match &said {
            Ok(out) => (if outdated { "The whole-computer host is up to date" } else { "Installed for the whole computer" }, last(out)),
            // All of it: the reason comes first, and what to do instead after it.
            Err(why) => (if outdated { "It was not updated" } else { "It was not installed" }, why.trim().to_owned()),
        };
        let mut core = self.core();
        core.whole_busy = false;
        if said.is_ok() {
            core.whole = Whole::now();
        }
        core.dialog = Some(Dialog::WholeDone { title: title.to_owned(), body });
        self.open(&mut core, None);
    }

    /// On the host's thread: read how things stand, and tell of what is new.
    fn refresh(&self) {
        let state = host::state();
        let update = host::update();
        let mut core = self.core();
        let before = core.state.clone();
        self.show_update(&mut core, update);
        // An update of this AppImage waits for the sharing service to be free.
        if core.service_behind && !connected(&state) {
            core.service_behind = false;
            host::restart_service();
        }
        if before.as_ref() == Some(&state) {
            return;
        }
        // A device that wasn't connected a moment ago is now. Not at this program's start: a
        // device already connected then is no news.
        let device = |s: &State| if let State::Sharing { client: Some(c), .. } = s { Some((c.name.clone(), c.since)) } else { None };
        if let (Some(before), Some((name, since))) = (before.as_ref(), device(&state))
            && device(before).is_none_or(|b| b.1 != since)
            && core.notify
        {
            self.notifier.send("device", &format!("{name} connected"), &format!("It is using {} now.", core.name));
            say(format_args!("notified: {name} connected"));
        }
        // A new device waits for a yes or no: ask, with the code it should be showing. The
        // question goes when it has been answered here or elsewhere, or its time is up.
        let pending = |s: &State| if let State::Sharing { pending, .. } = s { pending.clone() } else { None };
        let (was, now) = (before.as_ref().and_then(pending), pending(&state));
        if was != now {
            if core.asking.take().is_some() && now.is_none() {
                say(format_args!("the question was taken away: answered elsewhere, or its time is up"));
            }
            if let Some(device) = now {
                let name = if device.name.is_empty() { "A device".to_owned() } else { device.name.clone() };
                self.notifier.send("pair", &format!("{name} wants to pair"), &format!("Its code should be {}. Answer in Remoteman Host.", device.code));
                say(format_args!("asking: pair with {name}? code {}", device.code));
                core.asking = Some(device);
                self.open(&mut core, Some(Page::Devices));
            }
        }
        // The device answered for a file sent to it.
        let sent = |s: &State| if let State::Sharing { sent, .. } = s { Some(sent.clone()) } else { None };
        if let (Some(was), Some(now)) = (before.as_ref().and_then(sent), sent(&state))
            && now.answered > was.answered
        {
            let title = if now.ok { "The device has the file" } else { "The file didn't reach the device" };
            self.notifier.send("file", title, &now.said);
            core.news = Some(format!("{title}: {}", now.said));
        }
        let for_icon = state.clone();
        core.state = Some(state);
        Self::changed(&mut core);
        // With the core let go: the icon's update waits for the icon's thread, which may be in
        // a click that is waiting for the core.
        drop(core);
        let icon = self.icon.lock().unwrap().clone();
        if let Some(icon) = icon {
            icon.update(move |i| i.state = for_icon);
        }
    }

    /// Take how the whole-computer host's updates stand: tell of a newer one or of an update that
    /// has installed (once each), and move to the install's AppImage once an update has brought it
    /// past this program.
    fn show_update(&self, core: &mut Core, update: Option<Update>) {
        if core.update == update {
            return;
        }
        let daemon_changed = core.update.as_ref().map(|u| u.version.clone()) != update.as_ref().map(|u| u.version.clone());
        core.update = update.clone();
        Self::changed(core);
        if daemon_changed && let Some(better) = system::better_appimage() {
            self.move_to(core, &better);
        }
        let Some(u) = update else { return };
        // A newer host, once a run of this program (it installs itself where the owner said so,
        // and says so when it has); and the update, once it has installed.
        let news = match (u.state.as_str(), &u.newer) {
            ("available", Some(newer)) if u.mode != "install" && u.can_install => Some((newer.clone(), format!("remoteman host {newer} is available"), "Install it in Remoteman Host, on its Sharing page.".to_owned())),
            ("updated", _) => Some((u.version.clone(), format!("remoteman host is updated to {}", u.version), format!("It was {}.", u.words.trim_start_matches("updated from ").split(" to ").next().unwrap_or_default()))),
            _ => None,
        };
        static TOLD: Mutex<Option<String>> = Mutex::new(None);
        let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((version, title, text)) = news
            && told.as_deref() != Some(version.as_str())
        {
            self.notifier.send("update", &title, &text);
            say(format_args!("notified: {title}: {text}"));
            *told = Some(version);
        }
    }

    /// This AppImage's updates changed: show it; tell of a newer one where it isn't installed by
    /// itself; and once one is in place, restart into it (at once where the window is closed,
    /// from the window's Restart now otherwise).
    fn own_changed(&self) {
        let Some(own) = &self.own else { return };
        let status = own.status();
        let mut core = self.core();
        if core.own.as_ref() == Some(&status) {
            return;
        }
        let was = core.own.replace(status.clone());
        Self::changed(&mut core);
        let ready_now = status.ready.is_some() && was.as_ref().and_then(|w| w.ready.clone()) != status.ready;
        if ready_now {
            say(format_args!("updates: {}", status.words()));
            core.service_behind = true;
            if !core.window_open {
                self.restart_into_update(&mut core);
            }
            return;
        }
        let newly = status.newer.is_some() && was.as_ref().and_then(|w| w.newer.clone()) != status.newer;
        if newly && (status.mode != Mode::Install || !status.can_install()) {
            let newer = status.newer.clone().unwrap_or_else(remoteman_update::Version::this);
            let text = if status.can_install() { "Install it in Remoteman Host, under About.".to_owned() } else { format!("Download it from remoteman.ruxn.com: {}.", status.appimage.clone().err().unwrap_or_default()) };
            self.notifier.send("update", &format!("remoteman host {newer} is available"), &text);
        }
    }

    /// Start the version of this AppImage that an update put in place: the sharing service now
    /// if no device is connected (otherwise once none is), and this app, which leaves.
    fn restart_into_update(&self, core: &mut Core) {
        if core.service_behind && !core.state.as_ref().is_some_and(connected) {
            core.service_behind = false;
            host::restart_service();
        }
        if let Some(path) = core.own.as_ref().and_then(|o| o.appimage.clone().ok()) {
            self.move_to(core, &path);
        }
    }

    /// Give way to `appimage`'s Remoteman Host: start it, and leave once it has started. The host
    /// itself runs on.
    fn move_to(&self, core: &mut Core, appimage: &std::path::Path) {
        if core.quit || std::env::var_os("REMOTEMAN_NO_SWITCH").is_some() {
            return;
        }
        let mut command = system::command_for(appimage);
        command.env("REMOTEMAN_TRAY_AFTER", std::process::id().to_string());
        if !core.window_open {
            command.arg("--background");
        }
        match command.spawn() {
            Ok(_) => {
                say(format_args!("moved to {}", appimage.display()));
                core.quit = true;
                let _ = self.main.send(MainAsk::Quit);
            }
            Err(e) => say_err(format_args!("remoteman-tray: couldn't start {} ({e}); this one goes on", appimage.display())),
        }
    }

    /// Take the icon away (before the process ends, so the top bar doesn't keep a dead one).
    pub fn remove_icon(&self) {
        if let Some(icon) = self.icon.lock().unwrap().take() {
            icon.shutdown().wait();
        }
    }
}

/// Whether a device is connected to the host.
fn connected(state: &State) -> bool {
    matches!(state, State::Sharing { client: Some(_), .. }) || matches!(state, State::Sharing { devices, .. } if devices.iter().any(|d| d.connected))
}
