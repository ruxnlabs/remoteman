//! The window: the titlebar, the sidebar (Sharing, Devices, About), the page, a line of news in
//! the corner, and the dialogs (the pairing question, Revoke…, installing an update while a device
//! is connected, the whole-computer install). Drawn with remoteman-ui's parts in Guesthouse's look,
//! as Remoteman Host on Windows is, with the Linux host's own settings and words.
//!
//! What it shows is the controller's state (core.rs); what its owner does goes back as an `Action`.
//! The frame, its shadow and its buttons are the window's own: Wayland compositors such as GNOME's
//! draw none.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, AppContext, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, TitlebarOptions, Window, WindowBounds,
    WindowDecorations, WindowOptions, div, px,
};
use remoteman_ui::app_window as ui;
use remoteman_ui::components::{BtnKind, pill_badge};
use remoteman_ui::frame::{self, BlurRequest};
use remoteman_ui::window_buttons::ButtonLayout;
use remoteman_ui::{AccentColor, BackdropMode, CustomThemeColors, Palette, ThemeFlavor, drive, window_placement};

use crate::core::{Action, Controller, Core, Dialog, Page, Whole};
use crate::host::{self, Device, Pending, State, Update};
use remoteman_update::appimage::Status;
use remoteman_update::{Mode, State as UpdateState};
use crate::system::{self, GRAPHICS, GRAPHICS_SAID, UNLOCKS, sentence};
use crate::tray::words;

const TITLE: &str = "Remoteman Host";
const SIZE: (f32, f32) = (900.0, 680.0);
const MIN_SIZE: (f32, f32) = (640.0, 480.0);

pub struct HostWindow {
    ctrl: Controller,
    /// The theme asked for at the start (`--theme`): it stands over the one chosen.
    theme: ThemeFlavor,
    /// The look chosen on the About page (`system::look`).
    look: [usize; 3],
    blur: BlurRequest,
    /// The desktop's titlebar button layout, once the Settings portal has said it.
    buttons: Option<ButtonLayout>,
    /// The drop-down that is open, by its id.
    open_menu: Option<String>,
    /// The state's change count when last drawn.
    seen: u64,
}

/// Opens the window and runs until it closes (or the app ends).
pub fn run(ctrl: Controller, theme: ThemeFlavor) {
    gpui_platform::application().run(move |cx| {
        remoteman_ui::text_input::bind_keys(cx);
        let size = gpui::size(px(SIZE.0), px(SIZE.1));
        let (display_id, bounds) = window_placement::centered_window_bounds(size, cx);
        let look = system::look();
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some(TITLE.into()), appears_transparent: true, traffic_light_position: None }),
                window_background: look_of(look).1.framed_window_background(),
                display_id,
                window_min_size: Some(gpui::size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
                // The compositor draws no frame: the window draws its own.
                window_decorations: Some(WindowDecorations::Client),
                // The launcher entry's and the icon's name.
                app_id: Some("dev.remoteman.Host".into()),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title(TITLE);
                let view = cx.new(|cx| {
                    cx.observe_window_appearance(window, |_, window, _| window.refresh()).detach();
                    HostWindow { ctrl: ctrl.clone(), theme, look, blur: BlurRequest::default(), buttons: None, open_menu: None, seen: u64::MAX }
                });
                follow_button_layout(&view, cx);
                drive::attach(&view, window, cx);
                // What the controller changed, every 100 ms.
                let watched = view.clone();
                window
                    .spawn(cx, async move |cx| {
                        loop {
                            cx.background_executor().timer(Duration::from_millis(100)).await;
                            let done = cx.update(|window, cx| {
                                watched.update(cx, |view, cx| {
                                    let (changes, raise, quit) = {
                                        let mut core = view.ctrl.core();
                                        let raise = std::mem::take(&mut core.raise);
                                        (core.changes, raise, core.quit)
                                    };
                                    if quit {
                                        cx.quit();
                                        return;
                                    }
                                    if raise {
                                        window.activate_window();
                                    }
                                    if changes != view.seen {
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
            let opened = opened.await;
            cx.update(|cx| {
                match opened {
                    Ok(_) => system::say(format_args!("window: open")),
                    Err(e) => {
                        system::say_err(format_args!("remoteman-tray: the window couldn't open ({e})"));
                        cx.quit();
                    }
                }
                cx.activate(true);
            });
        })
        .detach();
    });
}

/// The titlebar's buttons follow the desktop's layout, from the Settings portal, and its changes.
/// With no portal, or none within a second, they are minimize, maximize and close on the right.
fn follow_button_layout(view: &gpui::Entity<HostWindow>, cx: &mut gpui::App) {
    view.update(cx, |_, cx| {
        cx.spawn(async move |this, cx| {
            frame::watch_button_layout(|layout| {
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

/// The rows of a page, gathered into cards: a heading starts a new card.
struct Cards<'a> {
    p: &'a Palette,
    parts: Vec<AnyElement>,
    heading: Option<String>,
    rows: Vec<AnyElement>,
}

impl<'a> Cards<'a> {
    fn new(title: &str, p: &'a Palette) -> Self {
        Cards { p, parts: vec![ui::page_title(title, p)], heading: None, rows: Vec::new() }
    }

    fn row(&mut self, title: &str, words: Option<&str>, right: Option<AnyElement>) {
        let first = self.rows.is_empty();
        self.rows.push(ui::row(title, words, right, first, self.p));
    }

    fn add(&mut self, element: AnyElement) {
        self.rows.push(element);
    }

    fn heading(&mut self, heading: &str) {
        self.flush();
        self.heading = Some(heading.to_string());
    }

    fn flush(&mut self) {
        if !self.rows.is_empty() || self.heading.is_some() {
            let rows = std::mem::take(&mut self.rows);
            self.parts.push(ui::section(self.heading.take().as_deref(), rows, self.p));
        }
    }

    fn done(mut self) -> Vec<AnyElement> {
        self.flush();
        self.parts
    }
}

type Click = Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static>;

impl HostWindow {
    /// A button's handler that does `action`.
    fn on(&self, action: Action) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
        let ctrl = self.ctrl.clone();
        move |_, window, _| {
            ctrl.act(action.clone());
            window.refresh();
        }
    }

    /// A switch's handler: `action` with what it was switched to.
    fn on_switch(&self, action: fn(bool) -> Action) -> impl Fn(bool, &mut Window, &mut gpui::App) + 'static {
        let ctrl = self.ctrl.clone();
        move |on, window, _| {
            ctrl.act(action(on));
            window.refresh();
        }
    }

    fn tell(&self, words: &str) -> Click {
        Box::new(self.on(Action::Tell(words.to_owned())))
    }

    /// A drop-down whose choice becomes words for the host: `words[i]` for choice `i`.
    #[allow(clippy::too_many_arguments, reason = "a drop-down and what its choices tell the host")]
    fn dropdown(&self, id: &str, name: &str, options: &[&str], selected: usize, enabled: bool, words: Vec<String>, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let options: Vec<String> = options.iter().map(|o| o.to_string()).collect();
        let key = id.to_owned();
        let open = self.open_menu.as_deref() == Some(id);
        let view = cx.entity().downgrade();
        let on_open = move |now: bool, window: &mut Window, cx: &mut gpui::App| {
            let key = key.clone();
            let _ = view.update(cx, |view, cx| {
                view.open_menu = if now { Some(key) } else { None };
                cx.notify();
            });
            window.refresh();
        };
        let ctrl = self.ctrl.clone();
        let on_pick = move |i: usize, window: &mut Window, _: &mut gpui::App| {
            if i != selected
                && let Some(words) = words.get(i)
            {
                ctrl.act(Action::Tell(words.clone()));
            }
            window.refresh();
        };
        ui::dropdown(id, name, &options, selected, enabled, open, p, on_open, on_pick)
    }

    fn palette(&self, window: &Window) -> Palette {
        let (theme, backdrop, accent) = look_of(self.look);
        Palette::build(if self.theme == ThemeFlavor::System { theme } else { self.theme }, accent, backdrop, &CustomThemeColors::default(), window.appearance())
    }

    /// A drop-down for one part of the window's look (`which`: theme, backdrop, accent).
    fn look_dropdown(&self, which: usize, name: &str, options: &[(&str, &str)], p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let options: Vec<String> = options.iter().map(|o| o.1.to_owned()).collect();
        let id = format!("look-{which}");
        let open = self.open_menu.as_deref() == Some(id.as_str());
        let (view, key) = (cx.entity().downgrade(), id.clone());
        let on_open = move |now: bool, window: &mut Window, cx: &mut gpui::App| {
            let key = key.clone();
            let _ = view.update(cx, |view, cx| {
                view.open_menu = if now { Some(key) } else { None };
                cx.notify();
            });
            window.refresh();
        };
        let view = cx.entity().downgrade();
        let on_pick = move |i: usize, window: &mut Window, cx: &mut gpui::App| {
            let _ = view.update(cx, |view, cx| {
                view.look[which] = i;
                if let Err(e) = system::set_look(view.look) {
                    eprintln!("remoteman-tray: the look couldn't be kept: {e}");
                }
                window.set_background_appearance(look_of(view.look).1.framed_window_background());
                cx.notify();
            });
            window.refresh();
        };
        ui::dropdown(&id, name, &options, self.look[which], true, open, p, on_open, on_pick)
    }
}

/// The theme's values for a look as it is kept.
fn look_of(look: [usize; 3]) -> (ThemeFlavor, BackdropMode, AccentColor) {
    use remoteman_ui::theme::{LOOK_ACCENTS, LOOK_BACKDROPS, LOOK_THEMES, look_of};
    look_of(LOOK_THEMES[look[0].min(2)].0, LOOK_BACKDROPS[look[1].min(2)].0, LOOK_ACCENTS[look[2].min(2)].0)
}

impl Render for HostWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drive::begin_frame();
        let core = self.ctrl.snapshot();
        self.seen = core.changes;
        let p = self.palette(window);
        let layout = self.buttons.clone().unwrap_or_else(|| ButtonLayout { left: Vec::new(), right: Vec::new() });
        let titlebar = ui::titlebar("remoteman host", window.is_maximized(), &layout, Rc::new(|window, _| window.remove_window()), &p);

        let nav = |page: Page, label: &str| ui::nav_item(page.tag(), label, core.page == page, &p, self.on(Action::Page(page))).into_any_element();
        let mut side = vec![nav(Page::Sharing, "Sharing"), nav(Page::Devices, "Devices"), nav(Page::About, "About")];
        side.push(div().flex_1().into_any_element());
        side.push(div().px(px(8.0)).pb(px(4.0)).child(state_pill(&core, &p)).into_any_element());
        let sidebar = ui::sidebar(side, &p);

        let parts = match core.page {
            Page::Sharing => self.sharing(&core, &p, cx),
            Page::Devices => self.devices(&core, &p, cx),
            Page::About => self.about(&core, &p, cx),
        };
        let page = div()
            .id("page")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(p.main_bg)
            .overflow_y_scroll()
            .child(div().w_full().max_w(px(880.0)).px(px(28.0)).pt(px(18.0)).pb(px(28.0)).flex().flex_col().gap(px(14.0)).children(parts));

        // No background of its own: the sidebar and the page paint theirs over the backdrop (two
        // translucent layers stacked would hide its blur).
        let mut root: Div = div()
            .size_full()
            .relative()
            .text_color(p.text)
            .flex()
            .flex_col()
            .child(titlebar)
            .child(div().flex_1().min_h_0().flex().child(sidebar).child(page));
        if let Some(news) = &core.news {
            root = root.child(ui::toast(news, &p, self.on(Action::NewsClosed)));
        }
        // One dialog at a time: the pairing question goes first. Closing the window with it open
        // doesn't answer it (it is asked again in the next window, until the host's time is up).
        if let Some(pending) = &core.asking {
            root = root.child(self.pair_dialog(pending, &p));
        } else if let Some(dialog) = &core.dialog {
            root = root.child(self.dialog(dialog, &core, &p));
        }
        drive::end_frame();
        frame::framed(root, &p, window, &mut self.blur)
    }
}

/// The state in a word or two, at the bottom of the sidebar.
fn state_pill(core: &Core, p: &Palette) -> AnyElement {
    let (fg, bg, words) = match &core.state {
        None => (p.muted, p.surface0, "Asking the host…"),
        Some(State::Failed(_)) => (p.red, p.red_bg, "Sharing couldn't start"),
        Some(State::Paused) => (p.amber, p.amber_bg, "Not sharing"),
        Some(State::Sharing { client: Some(_), .. }) => (p.green, p.green_bg, "Device connected"),
        Some(State::Sharing { .. }) => (p.green, p.green_bg, "Sharing on"),
    };
    drive::text(words);
    pill_badge(words, fg, bg, true).into_any_element()
}

// ---- The pages ----

impl HostWindow {
    fn sharing(&self, core: &Core, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut c = Cards::new("Sharing", p);
        if let Some(u) = &core.update {
            self.update_notice(u, &mut c, p);
        }
        let name = &core.name;
        let sharing = matches!(core.state, Some(State::Sharing { .. }));
        let words_on = if sharing { format!("Sharing {name}. Paired devices can connect while it is on.") } else { "Off: no device can connect.".to_owned() };
        c.row("Share this computer", Some(&words_on), Some(ui::switch("share", "Share this computer", sharing, core.state.is_some(), p, self.on_switch(Action::Share))));
        if let Some(state) = &core.state {
            let (title, lines) = words(state, name);
            let mut buttons: Vec<AnyElement> = Vec::new();
            if let State::Sharing { client: Some(_), files, .. } = state {
                if *files {
                    buttons.push(ui::button("send", "Send a file…", BtnKind::Secondary, true, p, self.on(Action::SendFile)));
                }
                buttons.push(ui::button("drop", "Disconnect", BtnKind::Secondary, true, p, self.tell("drop")));
            }
            // Pairing open with no device connected: the state's own row says so, with the way to close it.
            if let State::Sharing { client: None, pairing: true, .. } = state {
                buttons.push(ui::button("pair-off", "Close pairing", BtnKind::Secondary, true, p, self.tell("pair off")));
            }
            let right = (!buttons.is_empty()).then(|| div().flex().gap(px(8.0)).children(buttons).into_any_element());
            c.row(&title, Some(&lines.join("\n")), right);
        }
        match &core.state {
            Some(State::Sharing { pairing: false, .. }) => {
                c.row("Pair a device", Some("On the device, choose to add a computer and pick this one, or enter its address. You compare a code here."), Some(ui::button("pair-on", "Pair a device…", BtnKind::Primary, true, p, self.on(Action::Pair))));
            }
            Some(State::Sharing { pairing: true, client: Some(_), .. }) => {
                c.row("Pairing is open", Some("The next new device to connect is paired, once you say yes here; then pairing closes."), Some(ui::button("pair-off", "Close pairing", BtnKind::Secondary, true, p, self.tell("pair off"))));
            }
            _ => {}
        }

        c.heading("This app");
        c.row(
            "Open Remoteman Host when I sign in",
            Some("The icon in the top bar. Sharing itself starts at sign-in once it has been turned on"),
            Some(ui::switch("autostart", "Open Remoteman Host when I sign in", core.autostart, true, p, self.on_switch(Action::Autostart))),
        );
        c.row("Notify me when a device connects", None, Some(ui::switch("notify", "Notify me when a device connects", core.notify, true, p, self.on_switch(Action::Notify))));

        match &core.whole {
            Whole::Hidden => {}
            Whole::Offer => {
                c.heading("Before anyone has signed in");
                c.row(
                    "Install for the whole computer",
                    Some("As it is, devices reach this computer only while you are signed in and it is unlocked or may be unlocked for them. Installed for the whole computer, sharing starts when the computer does: a device is shown the login screen when nobody is signed in."),
                    Some(ui::button("whole", if core.whole_busy { "Installing…" } else { "Install…" }, BtnKind::Secondary, !core.whole_busy, p, self.on(Action::Whole))),
                );
            }
            Whole::Outdated(version) => {
                c.heading("The whole-computer host is out of date");
                let said = format!(
                    "It was installed from an older version of this app{}, and keeps running that version until it is installed again from this one ({}). Your paired devices and settings stay as they are.",
                    version.as_ref().map(|v| format!(" ({v})")).unwrap_or_default(),
                    env!("CARGO_PKG_VERSION")
                );
                c.row("Update the whole-computer host", Some(&said), Some(ui::button("whole", if core.whole_busy { "Updating…" } else { "Update…" }, BtnKind::Primary, !core.whole_busy, p, self.on(Action::Whole))));
            }
            Whole::Unsupported(manager) => {
                c.heading("Before anyone has signed in");
                c.row("Sharing before anyone has signed in", Some(&format!("Devices reach this computer while you are signed in and it is unlocked or may be unlocked for them. Sharing before anyone has signed in needs GDM or Plasma Login as the login screen, and {manager}")), None);
            }
        }

        if let Some(State::Sharing { graphics, .. }) = &core.state
            && graphics.two
        {
            c.heading("Picture");
            let said = if graphics.now.is_empty() { GRAPHICS_SAID.to_owned() } else { format!("{GRAPHICS_SAID} Now: {}.", graphics.now) };
            let selected = GRAPHICS.iter().position(|g| g.0 == graphics.chosen).unwrap_or(0);
            let words = GRAPHICS.iter().map(|g| format!("allow graphics {}", g.0)).collect();
            c.row("Graphics card", Some(&said), Some(self.dropdown("graphics", "Graphics card", &GRAPHICS.map(|g| g.1), selected, true, words, p, cx)));
        }
        c.done()
    }

    fn devices(&self, core: &Core, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut c = Cards::new("Devices", p);
        let sharing = match &core.state {
            Some(State::Sharing { fingerprint, port, pairing, clipboard, files, unlock, devices, .. }) => Some((fingerprint, *port, *pairing, *clipboard, *files, unlock, devices)),
            _ => None,
        };
        match sharing {
            Some((.., true, _, _, _, _)) => c.row("Pairing is open", Some("The next new device to connect is paired, once you say yes here; then pairing closes."), Some(ui::button("pair-off", "Close pairing", BtnKind::Secondary, true, p, self.tell("pair off")))),
            _ => c.row("Pair a device", Some(if sharing.is_some() { "Open pairing for one new device." } else { "Shown while sharing is on" }), Some(ui::button("pair-on", "Pair a device…", BtnKind::Primary, sharing.is_some(), p, self.on(Action::Pair)))),
        }

        c.heading("Paired devices");
        match sharing {
            None => c.row("Shown while sharing is on", None, None),
            Some((.., devices)) if devices.is_empty() => c.row("No device is paired yet", None, None),
            Some((.., devices)) => {
                for (i, d) in devices.iter().enumerate() {
                    let mut actions: Vec<AnyElement> = Vec::new();
                    if d.connected {
                        actions.push(ui::button(&format!("drop-{i}"), "Disconnect", BtnKind::Secondary, true, p, self.tell("drop")));
                    }
                    actions.push(ui::button_named(&format!("revoke-{i}"), "Revoke…", &format!("Revoke {}", d.name), BtnKind::Danger, true, p, self.on(Action::Revoke(d.clone()))));
                    c.row(&d.name, Some(if d.connected { "Connected now" } else { "Paired" }), Some(div().flex().gap(px(8.0)).children(actions).into_any_element()));
                }
            }
        }
        c.add(div().pb(px(8.0)).child(ui::caption("A revoked device has to be paired again before it can connect.", p)).into_any_element());

        c.heading("Clipboard and files");
        let (clipboard, files) = sharing.map(|s| (s.3, s.4)).unwrap_or_default();
        let allow = |what: &'static str| move |on: bool| Action::Tell(format!("allow {what} {}", if on { "on" } else { "off" }));
        let ctrl = self.ctrl.clone();
        let switch_to = move |what: &'static str| {
            let ctrl = ctrl.clone();
            move |on: bool, window: &mut Window, _: &mut gpui::App| {
                ctrl.act(allow(what)(on));
                window.refresh();
            }
        };
        c.row(
            "Share the clipboard with devices",
            Some("Text and pictures copied on either side can be pasted on the other"),
            Some(ui::switch("clipboard", "Share the clipboard with devices", clipboard, sharing.is_some(), p, switch_to("clipboard"))),
        );
        c.row("Receive files from devices", Some("Into Downloads, never over an existing file"), Some(ui::switch("files", "Receive files from devices", files, sharing.is_some(), p, switch_to("files"))));

        c.heading("When this computer is locked");
        let unlock = sharing.map(|s| UNLOCKS.iter().position(|u| u.0 == s.5).unwrap_or(0)).unwrap_or(0);
        let words = UNLOCKS.iter().map(|u| format!("allow unlock {}", u.0)).collect();
        c.row(
            "A paired device",
            Some("Unlocked for a device, this computer's own screens stay off unless the device mirrors them, and it locks again when the device leaves"),
            Some(self.dropdown("unlock", "A paired device", &UNLOCKS.map(|u| u.1), unlock, sharing.is_some(), words, p, cx)),
        );

        c.heading("Address and key");
        match sharing {
            Some((fingerprint, port, ..)) => {
                let (name, ip) = host::reach(port);
                c.row("Address", Some(&if ip.is_empty() { name } else { format!("{name}  ·  also {ip}") }), None);
                c.row("Key fingerprint", Some(&format!("{}\nA device shows the same fingerprint once it is paired", host::short_key(fingerprint))), None);
            }
            None => {
                c.row("Address", Some("Shown while sharing is on"), None);
                c.row("Key fingerprint", Some("Shown while sharing is on"), None);
            }
        }
        c.done()
    }

    fn about(&self, core: &Core, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut c = Cards::new("About", p);
        c.row(
            "remoteman host",
            Some(&format!("Version {}. Shares this computer's screen with your paired devices. The host runs on its own: closing this window leaves it sharing as it is.", env!("CARGO_PKG_VERSION"))),
            None,
        );
        let host = match &core.state {
            None => "Not asked yet".to_owned(),
            Some(State::Sharing { port, .. }) => format!("Running, listening on port {port}"),
            Some(State::Paused) => "Not sharing: no device can connect".to_owned(),
            Some(State::Failed(why)) => sentence(why),
        };
        c.row("Host", Some(&host), None);
        {
            use remoteman_ui::theme::{LOOK_ACCENTS, LOOK_BACKDROPS, LOOK_THEMES};
            c.heading("Appearance");
            c.row("Theme", None, Some(self.look_dropdown(0, "Theme", &LOOK_THEMES, p, cx)));
            c.row("Backdrop", Some("What shows behind the window: the desktop blurred, less of it, or nothing"), Some(self.look_dropdown(1, "Backdrop", &LOOK_BACKDROPS, p, cx)));
            c.row("Accent colour", None, Some(self.look_dropdown(2, "Accent colour", &LOOK_ACCENTS, p, cx)));
        }
        // The whole-computer host's updates where its daemon says how they stand; otherwise this
        // AppImage's own; with neither (not an AppImage), nothing.
        let Some(u) = &core.update else {
            if let Some(own) = &core.own {
                self.own_updates(own, &mut c, p);
            }
            return c.done();
        };
        c.heading("Updates");
        self.update_notice(u, &mut c, p);
        let mut said = sentence(&u.words);
        if u.mode == "off" {
            said.push_str(" The host doesn't look for updates by itself.");
        }
        c.row(&format!("Version {}", u.version), Some(&said), Some(ui::button("check", "Check now", BtnKind::Secondary, !u.busy(), p, self.tell("update check"))));
        let auto = u.mode == "install";
        let about = if u.said {
            format!("Set by the host's command line (--updates {}).", u.mode)
        } else if !u.can_install {
            sentence(&u.why_not)
        } else {
            "When there is a new version and no device is connected. The host restarts for a minute or two while it installs, and this app with it.".to_owned()
        };
        let ctrl = self.ctrl.clone();
        let toggled = move |now: bool, window: &mut Window, _: &mut gpui::App| {
            if now != auto {
                ctrl.act(Action::Tell(format!("set updates {}", if now { "install" } else { "check" })));
            }
            window.refresh();
        };
        c.row("Install updates by themselves", Some(&about), Some(ui::switch("auto-update", "Install updates by themselves", auto, !u.said && u.can_install, p, toggled)));
        c.done()
    }

    /// This AppImage's own updates (crates/remoteman-update/src/appimage.rs): what is ready or
    /// available, Check now, and the switch to install them by themselves.
    fn own_updates(&self, own: &Status, c: &mut Cards, p: &Palette) {
        c.heading("Updates");
        if let Some(ready) = &own.ready {
            c.row(
                &format!("remoteman host {ready} is ready"),
                Some("It is in place of this AppImage and runs from the next start. Restarting takes a few seconds; sharing restarts with it once no device is connected."),
                Some(ui::button("own-restart", "Restart now", BtnKind::Primary, true, p, self.on(Action::OwnRestart))),
            );
        } else if let Some(newer) = &own.newer {
            let (said, button) = match (&own.state, &own.appimage) {
                (UpdateState::Downloading(_), _) => (format!("Downloading {newer}…"), None),
                (_, Err(why)) => (format!("This AppImage is {}. {}", own.this, sentence(why)), None),
                (UpdateState::Failed(why), _) => (format!("This AppImage is {}. {}", own.this, sentence(why)), Some("Try again")),
                _ => (format!("This AppImage is {}. Installing puts {newer} from remoteman.ruxn.com in its place.", own.this), Some("Install")),
            };
            let button = button.map(|text| ui::button("own-install", text, BtnKind::Primary, true, p, self.on(Action::OwnInstall)));
            c.row(&format!("remoteman host {newer} is available"), Some(&said), button);
        }
        let mut said = sentence(&own.words());
        if own.mode == Mode::Off {
            said.push_str(" It doesn't look for updates by itself.");
        }
        c.row(&format!("Version {}", own.this), Some(&said), Some(ui::button("own-check", "Check now", BtnKind::Secondary, !own.busy(), p, self.on(Action::OwnCheck))));
        let auto = own.mode == Mode::Install && own.can_install();
        let about = match &own.appimage {
            Ok(path) => format!("New versions are put in place of {}, and run from the next start.", path.display()),
            Err(why) => sentence(why),
        };
        let ctrl = self.ctrl.clone();
        let toggled = move |now: bool, window: &mut Window, _: &mut gpui::App| {
            if now != auto {
                ctrl.act(Action::OwnAuto(now));
            }
            window.refresh();
        };
        c.row("Install updates by themselves", Some(&about), Some(ui::switch("own-auto", "Install updates by themselves", auto, own.can_install(), p, toggled)));
    }

    /// The row that says a newer host is out, with Install (or why it can't be, or how it goes).
    /// Nothing while there is nothing newer.
    fn update_notice(&self, u: &Update, c: &mut Cards, p: &Palette) {
        let Some(newer) = u.newer.as_deref() else { return };
        let title = format!("remoteman host {newer} is available");
        let (said, button) = match u.state.as_str() {
            "downloading" => (format!("Downloading {newer}…"), None),
            "installing" => (format!("Installing {newer}: the host restarts, and this app closes and comes back in a minute or two."), None),
            _ if !u.can_install => (format!("This computer has {}. {}", u.version, sentence(&u.why_not)), None),
            "failed" => (format!("This computer has {}. {}", u.version, sentence(&u.words)), Some("Try again")),
            _ => (format!("This computer has {}, and installing gets {newer} from remoteman.ruxn.com. It takes a minute or two, while no device can connect.", u.version), Some("Install")),
        };
        let button = button.map(|text| ui::button("install", text, BtnKind::Primary, true, p, self.on(Action::Install)));
        c.row(&title, Some(&said), button);
    }

    /// The question put to the owner when a new device wants to pair.
    fn pair_dialog(&self, pending: &Pending, p: &Palette) -> AnyElement {
        let name = if pending.name.is_empty() { "a device" } else { pending.name.as_str() };
        drive::text(&pending.code);
        ui::dialog(
            &format!("Pair with {name}?"),
            vec![
                dialog_words("It wants to use this computer. It should be showing this code:", p),
                div()
                    .w_full()
                    .py(px(6.0))
                    .rounded(px(10.0))
                    .bg(p.well_bg)
                    .flex()
                    .justify_center()
                    .text_size(px(40.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(pending.code.clone())
                    .into_any_element(),
                dialog_words("Decline if it shows another code, or if you didn't start this.", p),
            ],
            vec![
                ui::button("pair-refuse", "Decline", BtnKind::Secondary, true, p, self.on(Action::Answer(false))),
                ui::button("pair-accept", "Pair", BtnKind::Primary, true, p, self.on(Action::Answer(true))),
            ],
            p,
        )
    }

    fn dialog(&self, dialog: &Dialog, core: &Core, p: &Palette) -> AnyElement {
        match dialog {
            Dialog::Revoke(device) => self.revoke_dialog(device, p),
            Dialog::InstallUpdate { newer, device } => ui::dialog(
                &format!("Install remoteman host {newer} now?"),
                vec![dialog_words(&format!("{device} is connected. Installing disconnects it, and no device can connect for a minute or two while the host restarts."), p)],
                vec![
                    ui::button("install-no", "Not now", BtnKind::Secondary, true, p, self.on(Action::Installed(false))),
                    ui::button("install-yes", "Disconnect and install", BtnKind::Primary, true, p, self.on(Action::Installed(true))),
                ],
                p,
            ),
            Dialog::Whole => {
                let outdated = matches!(core.whole, Whole::Outdated(_));
                let (title, said, yes) = if outdated {
                    (
                        "Update the whole-computer host?",
                        "The host in /usr/local/lib/remoteman is replaced with this version and restarted. A device connected now is disconnected for a moment. You are asked for an administrator's password.",
                        "Update",
                    )
                } else {
                    (
                        "Install for the whole computer?",
                        "The host is copied to /usr/local/lib/remoteman and starts with the computer from now on, as a system service. Your paired devices stay paired. You are asked for an administrator's password.\n\nTo undo it: run this AppImage in a terminal with sudo and the word remove.",
                        "Install",
                    )
                };
                ui::dialog(
                    title,
                    vec![dialog_words(said, p)],
                    vec![ui::button("whole-no", "Cancel", BtnKind::Secondary, true, p, self.on(Action::WholeYes(false))), ui::button("whole-yes", yes, BtnKind::Primary, true, p, self.on(Action::WholeYes(true)))],
                    p,
                )
            }
            Dialog::WholeDone { title, body } => ui::dialog(title, vec![dialog_words(body, p)], vec![ui::button("whole-ok", "OK", BtnKind::Primary, true, p, self.on(Action::CloseDialog))], p),
        }
    }

    fn revoke_dialog(&self, device: &Device, p: &Palette) -> AnyElement {
        ui::dialog(
            &format!("Revoke {}?", device.name),
            vec![dialog_words("It is disconnected if it is connected now, and has to be paired again before it can connect.", p)],
            vec![
                ui::button("revoke-cancel", "Cancel", BtnKind::Secondary, true, p, self.on(Action::Revoked(false))),
                ui::button("revoke-yes", "Revoke", BtnKind::Danger, true, p, self.on(Action::Revoked(true))),
            ],
            p,
        )
    }
}

fn dialog_words(text: &str, p: &Palette) -> AnyElement {
    for line in text.lines() {
        drive::text(line);
    }
    div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.subtext).child(text.to_string()).into_any_element()
}
