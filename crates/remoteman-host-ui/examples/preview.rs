//! The shared host window with a made-up host, on a Mac: `cargo run -p remoteman-host-ui
//! --example preview -- [sharing|devices|about] [--light|--dark]`. Nothing is told to any host.

#[cfg(target_os = "macos")]
fn main() {
    preview::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod preview {
    use std::rc::Rc;

    use gpui::{AppContext, Context, IntoElement, ParentElement, Render, Styled, TitlebarOptions, Window, WindowBounds, WindowOptions, div, point, px, size};
    use remoteman_host_ui::{self as shared, Act, Device, Do, Extras, Frame, Host, Look, Page, Permissions, Reach, RelayDisplay, Update, look_of};
    use remoteman_ui::shell::TitleBarChrome;
    use remoteman_ui::{CustomThemeColors, Palette, drive};

    struct Preview {
        page: Page,
        look: Look,
        open_menu: Option<String>,
        news: Option<String>,
        host: Host,
    }

    fn host() -> Host {
        let mut h = Host::asking("Mac", "Studio".into());
        h.reach = Reach::Sharing;
        h.settable = true;
        h.connected = true;
        h.can_send_file = true;
        h.status = Some(("iPad Pro is connected".into(), vec!["Connected 14 min".into(), "2732 × 2048 at 120 Hz".into(), "Extra display".into()]));
        h.devices = Some(vec![
            Device { name: "iPad Pro".into(), fingerprint: "c41e77a09b2d5f36".into(), connected: true, joined: false, view_only: false, permissions: Some(Permissions { input: true, clipboard: true, files: false, sound: true, mic: false, camera: false }) },
            Device { name: "Den PC".into(), fingerprint: "9b2d5f36c41e77a0".into(), connected: false, joined: false, view_only: true, permissions: Some(Permissions { input: false, clipboard: false, files: false, sound: true, mic: false, camera: false }) },
        ]);
        h.clipboard = Some(true);
        h.files = Some(false);
        h.second_device = Some(1);
        h.lock_on_leave = Some(true);
        h.speakers = Some(false);
        h.notify = Some(true);
        h.connections = Some(vec![
            ("iPad Pro connected".into(), "14 min ago · 10.0.0.12".into()),
            ("Den PC disconnected".into(), "Yesterday · 10.0.0.19".into()),
        ]);
        h.address = Some("studio.local".into());
        h.fingerprint = Some("c41e77a09b2d5f36aa".into());
        h.relay = Some(RelayDisplay {
            addr: "relay.example.com:7792".into(),
            state: "connected".into(),
            observed: Some("203.0.113.42:54120".into()),
            has_token: true,
            ..Default::default()
        });
        h.about = "Shares this Mac's screen and input with paired devices.".into();
        h.host_line = "Running · listening on port 7791".into();
        h.update = Some(Update { version: "0.1.22".into(), mode: "check".into(), state: "available".into(), words: "0.1.23 available".into(), newer: Some("0.1.23".into()), can_install: true, ..Default::default() });
        h
    }

    impl Render for Preview {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            drive::begin_frame();
            let (theme, backdrop, accent) = look_of(self.look);
            let p = Palette::build(theme, accent, backdrop, &CustomThemeColors::default(), window.appearance());
            let act: Act = {
                let view = cx.entity().downgrade();
                Rc::new(move |what, window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        match what {
                            Do::Page(page) => view.page = page,
                            Do::Menu(open) => view.open_menu = open,
                            Do::Look(look) => {
                                view.look = look;
                                window.set_background_appearance(look_of(look).1.window_background());
                            }
                            Do::NewsClosed => view.news = None,
                            other => view.news = Some(format!("{other:?}")),
                        }
                        cx.notify();
                    });
                })
            };
            let mut frame = Frame { host: &self.host, page: self.page, look: self.look, open_menu: self.open_menu.as_deref(), news: self.news.as_deref(), dialog: None, extras: Extras::default() };
            let titlebar = shared::title_bar(&frame, &act, &TitleBarChrome::macos(window.is_fullscreen()), &p);
            let body = shared::body(&mut frame, &act, &p);
            let over = shared::overlays(&mut frame, &act, &p);
            drive::end_frame();
            div().size_full().relative().text_color(p.text).flex().flex_col().child(titlebar).child(body).children(over)
        }
    }

    pub fn run() {
        let mut page = Page::Sharing;
        let mut look = Look::default();
        for arg in std::env::args().skip(1) {
            match arg.as_str() {
                "--light" => look = look.with(0, 1),
                "--dark" => look = look.with(0, 2),
                "--sharing" | "--overview" | "overview" => page = Page::Sharing,
                "--devices" => page = Page::Devices,
                "--about" | "--settings" | "settings" => page = Page::About,
                other => {
                    if let Some(parsed) = Page::from_tag(other) {
                        page = parsed;
                    }
                }
            }
        }
        gpui_platform::application().run(move |cx| {
            let bounds = gpui::Bounds::centered(None, size(px(900.0), px(680.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions { title: Some("RemoteMan Host".into()), appears_transparent: true, traffic_light_position: Some(point(px(16.0), px(18.0))) }),
                    app_owns_titlebar_drag: true,
                    window_background: look_of(look).1.window_background(),
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| {
                        cx.observe_window_appearance(window, |_, window, _| window.refresh()).detach();
                        Preview { page, look, open_menu: None, news: None, host: host() }
                    })
                },
            )
            .detach();
            cx.activate(true);
        });
    }
}
