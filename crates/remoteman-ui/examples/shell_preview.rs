//! Interactive macOS preview of `remoteman_ui::shell` and the upgraded neutral-grey controls:
//! `cargo run -p remoteman-ui --example shell_preview -- [--dark|--light]`.

#[cfg(target_os = "macos")]
fn main() {
    preview::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod preview {
    use std::rc::Rc;

    use gpui::{
        AnyElement, AppContext, Bounds, Context, CursorStyle, Div, Entity, FontWeight,
        InteractiveElement, IntoElement, ParentElement, Render, Role, StatefulInteractiveElement,
        Styled, TitlebarOptions, Window, WindowBounds, WindowOptions, div, point, px, rgba, size,
    };
    use remoteman_ui::app_window::{
        self, MenuItem, button, choices, dialog, dropdown, menu, page_title, row, section, switch,
        toast, words,
    };
    use remoteman_ui::components::{BtnKind, card, large_btn, pill_badge, setting_row};
    use remoteman_ui::shell::{
        self, FLOATING_BAR_OFFSET, FloatingBarItem, TabItem, TitleBarChrome, bar_pill,
        floating_bar, icon_tile, round_button, shell_window, title_bar,
    };
    use remoteman_ui::text_input::{TextInput, bind_keys, field};
    use remoteman_ui::theme::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor};
    use remoteman_ui::{Palette, drive};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Tab {
        Computers,
        Nearby,
        Settings,
    }

    #[derive(Clone, Copy)]
    struct Machine {
        id: &'static str,
        name: &'static str,
        role: &'static str,
        glyph: &'static str,
        tile_hex: u32,
        online: bool,
        busy: bool,
        detail: &'static str,
    }

    const MACHINES: [Machine; 4] = [
        Machine {
            id: "studio",
            name: "Studio Mac",
            role: "Apple M-series · macOS",
            glyph: "S",
            tile_hex: 0x3b82f6,
            online: true,
            busy: false,
            detail: "5120 × 2880 at 120 Hz · Direct LAN · 2 ms",
        },
        Machine {
            id: "workstation",
            name: "Workstation",
            role: "Desktop GPU · Windows 11",
            glyph: "W",
            tile_hex: 0x8b5cf6,
            online: true,
            busy: false,
            detail: "3840 × 2160 at 120 Hz · Hardware encode · 4 ms",
        },
        Machine {
            id: "linux-dev",
            name: "Linux Dev",
            role: "Headless Host · Wayland",
            glyph: "L",
            tile_hex: 0xf59e0b,
            online: true,
            busy: true,
            detail: "2560 × 1440 at 60 Hz · Updating host service",
        },
        Machine {
            id: "living-room",
            name: "Living Room PC",
            role: "HTPC · Sleeping",
            glyph: "P",
            tile_hex: 0x6b7280,
            online: false,
            busy: false,
            detail: "Offline · Wake on LAN available",
        },
    ];

    struct ShellPreview {
        tab: Tab,
        all_computers: bool,
        selected_machine: usize,
        flavor: ThemeFlavor,
        accent: AccentColor,
        backdrop: BackdropMode,
        hdr: bool,
        low_latency: bool,
        audio_passthrough: bool,
        codec_idx: usize,
        codec_open: bool,
        more_open: bool,
        show_dialog: bool,
        toast_msg: Option<String>,
        search_input: Entity<TextInput>,
    }

    impl ShellPreview {
        fn new(flavor: ThemeFlavor, cx: &mut Context<Self>) -> Self {
            Self {
                tab: Tab::Computers,
                all_computers: false,
                selected_machine: 0,
                flavor,
                accent: AccentColor::Blue,
                backdrop: BackdropMode::FrostedGlass,
                hdr: true,
                low_latency: true,
                audio_passthrough: false,
                codec_idx: 0,
                codec_open: false,
                more_open: false,
                show_dialog: false,
                toast_msg: None,
                search_input: cx.new(|cx| TextInput::new("Search computers or host address…", cx)),
            }
        }

        fn hero_card(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
            let m = &MACHINES[self.selected_machine];
            let (status_label, status_fg, status_bg) = if m.busy {
                ("Updating", p.amber, p.amber_bg)
            } else if m.online {
                ("Online", p.green, p.green_bg)
            } else {
                ("Offline", p.muted, p.surface0)
            };

            let connect_btn = large_btn(
                "hero-connect",
                if m.online { "Connect" } else { "Wake" },
                BtnKind::Primary,
                true,
                p,
                cx.listener(|v, _, _, cx| {
                    let name = MACHINES[v.selected_machine].name;
                    v.toast_msg = Some(format!("Opened preview session for {name}"));
                    cx.notify();
                }),
            );
            let details_btn = large_btn(
                "hero-dialog",
                "Show Dialog",
                BtnKind::Secondary,
                true,
                p,
                cx.listener(|v, _, _, cx| {
                    v.show_dialog = true;
                    cx.notify();
                }),
            );

            card(p)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(16.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(14.0))
                                .child(icon_tile(rgba((m.tile_hex << 8) | 0xff), m.glyph, 48.0, false))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(10.0))
                                                .child(
                                                    div()
                                                        .text_size(px(20.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(p.text)
                                                        .child(m.name),
                                                )
                                                .child(pill_badge(status_label, status_fg, status_bg, true)),
                                        )
                                        .child(div().text_size(px(13.0)).text_color(p.muted).child(m.role)),
                                ),
                        )
                        .child(div().flex().items_center().gap(px(8.0)).child(details_btn).child(connect_btn)),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .bg(p.rule),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(div().text_size(px(13.0)).text_color(p.subtext).child(m.detail))
                        .child(pill_badge("Relay Ready", p.accent, p.accent_bg, false)),
                )
                .into_any_element()
        }

        fn set<T: 'static>(
            cx: &mut Context<Self>,
            f: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        ) -> impl Fn(T, &mut Window, &mut gpui::App) + 'static {
            let view = cx.entity().downgrade();
            move |val, window, app| {
                let _ = view.update(app, |v, cx| {
                    f(v, val, window, cx);
                    cx.notify();
                });
            }
        }

        fn appearance_section(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
            let theme_idx = match self.flavor {
                ThemeFlavor::Dark => 0,
                ThemeFlavor::Light => 1,
                _ => 0,
            };
            let accent_idx = match self.accent {
                AccentColor::Blue => 0,
                AccentColor::Mauve => 1,
                AccentColor::Lavender => 2,
            };
            let backdrop_idx = match self.backdrop {
                BackdropMode::FrostedGlass => 0,
                BackdropMode::Subtle => 1,
                BackdropMode::Solid => 2,
            };

            let rows = vec![
                row(
                    "Theme",
                    Some("Switch between neutral-grey Dark and clean Light palettes"),
                    Some(choices(
                        "theme-choice",
                        "Theme",
                        &["Dark", "Light"],
                        theme_idx,
                        true,
                        p,
                        Self::set(cx, |v, i, _, _| {
                            v.flavor = if i == 1 { ThemeFlavor::Light } else { ThemeFlavor::Dark };
                        }),
                    )),
                    true,
                    p,
                ),
                row(
                    "Accent",
                    Some("Applied to primary buttons, switches, and focus rings"),
                    Some(choices(
                        "accent-choice",
                        "Accent",
                        &["Blue", "Mauve", "Lavender"],
                        accent_idx,
                        true,
                        p,
                        Self::set(cx, |v, i, _, _| {
                            v.accent = match i {
                                1 => AccentColor::Mauve,
                                2 => AccentColor::Lavender,
                                _ => AccentColor::Blue,
                            };
                        }),
                    )),
                    false,
                    p,
                ),
                row(
                    "Backdrop",
                    Some("Control the translucency behind the window shell"),
                    Some(choices(
                        "backdrop-choice",
                        "Backdrop",
                        &["Frosted Glass", "Subtle", "Solid"],
                        backdrop_idx,
                        true,
                        p,
                        Self::set(cx, |v, i, window, _| {
                            v.backdrop = match i {
                                1 => BackdropMode::Subtle,
                                2 => BackdropMode::Solid,
                                _ => BackdropMode::FrostedGlass,
                            };
                            window.set_background_appearance(v.backdrop.window_background());
                        }),
                    )),
                    false,
                    p,
                ),
            ];
            section(Some("Appearance"), rows, p)
        }

        fn session_section(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
            let codecs = vec!["HEVC 10-bit".into(), "AV1 Main".into(), "H.264 High".into()];
            let rows = vec![
                setting_row(
                    "Low-latency pacing",
                    "Match display refresh and bypass extra buffering",
                    switch("sw-low-latency", "Low-latency pacing", self.low_latency, true, p, Self::set(cx, |v, on, _, _| v.low_latency = on)),
                    p,
                )
                .into_any_element(),
                setting_row(
                    "HDR output",
                    "Forward wide-color frames when the host display supports HDR",
                    switch("sw-hdr", "HDR output", self.hdr, true, p, Self::set(cx, |v, on, _, _| v.hdr = on)),
                    p,
                )
                .into_any_element(),
                setting_row(
                    "Audio passthrough",
                    "Keep spatial audio channels untouched",
                    switch("sw-audio", "Audio passthrough", self.audio_passthrough, true, p, Self::set(cx, |v, on, _, _| v.audio_passthrough = on)),
                    p,
                )
                .into_any_element(),
                row(
                    "Video codec",
                    Some("Preferred hardware encoder when connecting"),
                    Some(dropdown(
                        "dd-codec",
                        "Video codec",
                        &codecs,
                        self.codec_idx,
                        true,
                        self.codec_open,
                        p,
                        Self::set(cx, |v, open, _, _| v.codec_open = open),
                        Self::set(cx, |v, idx, _, _| v.codec_idx = idx),
                    )),
                    false,
                    p,
                ),
                row(
                    "Filter",
                    Some("Pill text input rendered with IME and focus ring"),
                    Some(div().w(px(260.0)).child(field(&self.search_input, "Filter", p, cx)).into_any_element()),
                    false,
                    p,
                ),
            ];
            section(Some("Session Controls"), rows, p)
        }

        fn build_floating_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
            let items: Vec<FloatingBarItem> = MACHINES
                .iter()
                .enumerate()
                .map(|(idx, m)| {
                    let selected = !self.all_computers && self.selected_machine == idx;
                    let dot = if m.busy {
                        p.amber
                    } else if m.online {
                        p.live
                    } else {
                        p.muted
                    };
                    let view = cx.entity().downgrade();
                    FloatingBarItem {
                        id: m.id.into(),
                        label: Some(m.name.into()),
                        aria_label: m.name.into(),
                        icon: Some(icon_tile(rgba((m.tile_hex << 8) | 0xff), m.glyph, 24.0, true).into_any_element()),
                        status_dot: Some(dot),
                        selected,
                        muted: !m.online,
                        on_click: Rc::new(move |_, _, cx| {
                            let _ = view.update(cx, |v, cx| {
                                v.all_computers = false;
                                v.selected_machine = idx;
                                v.tab = Tab::Computers;
                                cx.notify();
                            });
                        }),
                    }
                })
                .collect();

            let hover = p.surface0;
            let add_btn = div()
                .id("float-add")
                .role(Role::Button)
                .aria_label("Add computer")
                .size(px(34.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(16.0))
                .text_color(p.subtext)
                .cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(|v, _, _, cx| {
                    v.show_dialog = true;
                    cx.notify();
                }))
                .child("+");

            floating_bar(items, Some(add_btn.into_any_element()), FLOATING_BAR_OFFSET, p)
        }
    }

    impl Render for ShellPreview {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            drive::begin_frame();
            let p = Palette::build(
                self.flavor,
                self.accent,
                self.backdrop,
                &CustomThemeColors::default(),
                window.appearance(),
            );
            let chrome = TitleBarChrome::macos(window.is_fullscreen());

            let left = bar_pill(
                "tb-all",
                "All Computers",
                self.all_computers,
                &p,
                cx.listener(|v, _, _, cx| {
                    v.all_computers = !v.all_computers;
                    cx.notify();
                }),
            )
            .into_any_element();

            let tab_defs = [
                ("computers", "Computers", Tab::Computers),
                ("nearby", "Nearby", Tab::Nearby),
                ("settings", "Settings", Tab::Settings),
            ];
            let tabs: Vec<TabItem> = tab_defs
                .into_iter()
                .map(|(id, label, tab)| {
                    let view = cx.entity().downgrade();
                    TabItem {
                        id: id.into(),
                        label: label.into(),
                        selected: self.tab == tab,
                        on_click: Rc::new(move |_, _, cx| {
                            let _ = view.update(cx, |v, cx| {
                                v.tab = tab;
                                cx.notify();
                            });
                        }),
                    }
                })
                .collect();

            let search_btn = round_button(
                "tb-search",
                "⌕",
                "Search",
                false,
                &p,
                cx.listener(|v, _, _, cx| {
                    v.toast_msg = Some("Quick search triggered".into());
                    cx.notify();
                }),
            )
            .into_any_element();

            let more_hover = p.surface1;
            let more_btn = div()
                .id("tb-more")
                .role(Role::Button)
                .aria_label("More")
                .occlude()
                .size(px(shell::PILL_HEIGHT))
                .flex_shrink_0()
                .rounded_full()
                .bg(if self.more_open { p.selected } else { p.surface0 })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(15.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .hover(move |s| s.bg(more_hover))
                .child("⋯");
            let more_menu = menu(
                "tb-more-menu",
                "More",
                more_btn,
                vec![
                    MenuItem::new(
                        if p.is_dark { "Switch to Light Theme" } else { "Switch to Dark Theme" },
                        cx.listener(|v, _, _, cx| {
                            v.flavor = if v.flavor == ThemeFlavor::Light {
                                ThemeFlavor::Dark
                            } else {
                                ThemeFlavor::Light
                            };
                            cx.notify();
                        }),
                    ),
                    MenuItem::new(
                        "Open Preview Dialog",
                        cx.listener(|v, _, _, cx| {
                            v.show_dialog = true;
                            cx.notify();
                        }),
                    ),
                    MenuItem::note(""),
                    MenuItem::new(
                        "Show Toast",
                        cx.listener(|v, _, _, cx| {
                            v.toast_msg = Some("Toast refreshed from title bar menu".into());
                            cx.notify();
                        }),
                    ),
                ],
                self.more_open,
                true,
                &p,
                Self::set(cx, |v, open, _, _| v.more_open = open),
            );

            let bar = title_bar(Some(left), tabs, vec![search_btn, more_menu], &chrome, &p);

            let title = if self.all_computers {
                "All Computers"
            } else {
                match self.tab {
                    Tab::Computers => MACHINES[self.selected_machine].name,
                    Tab::Nearby => "Nearby",
                    Tab::Settings => "Settings",
                }
            };

            let body = div()
                .id("preview-scroll")
                .size_full()
                .overflow_y_scroll()
                .px(px(28.0))
                .pt(px(22.0))
                .pb(px(84.0))
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(780.0))
                        .flex()
                        .flex_col()
                        .gap(px(18.0))
                        .child(page_title(title, &p))
                        .child(self.hero_card(&p, cx))
                        .child(self.appearance_section(&p, cx))
                        .child(self.session_section(&p, cx)),
                )
                .into_any_element();

            let float_bar = self.build_floating_bar(&p, cx);

            let mut overlays: Vec<AnyElement> = Vec::new();
            if let Some(msg) = &self.toast_msg {
                overlays.push(toast(
                    msg,
                    &p,
                    cx.listener(|v, _, _, cx| {
                        v.toast_msg = None;
                        cx.notify();
                    }),
                ));
            }
            if self.show_dialog {
                overlays.push(dialog(
                    "Add computer",
                    vec![
                        words("Enter a pairing code from another host running RemoteMan.", &p),
                        app_window::inset(
                            vec![
                                words("Studio Mac · studio.local", &p),
                                app_window::caption("Fingerprint: a1b2 c3d4 e5f6", &p),
                            ],
                            &p,
                        ),
                    ],
                    vec![
                        button(
                            "dlg-cancel",
                            "Cancel",
                            BtnKind::Secondary,
                            true,
                            &p,
                            cx.listener(|v, _, _, cx| {
                                v.show_dialog = false;
                                cx.notify();
                            }),
                        ),
                        button(
                            "dlg-pair",
                            "Pair",
                            BtnKind::Primary,
                            true,
                            &p,
                            cx.listener(|v, _, _, cx| {
                                v.show_dialog = false;
                                v.toast_msg = Some("Preview pairing request sent".into());
                                cx.notify();
                            }),
                        ),
                    ],
                    &p,
                ));
            }

            drive::end_frame();
            shell_window(bar, body, Some(float_bar), overlays, &p)
        }
    }

    pub fn run() {
        let flavor = if std::env::args().any(|a| a == "--light") {
            ThemeFlavor::Light
        } else {
            ThemeFlavor::Dark
        };
        gpui_platform::application().run(move |cx| {
            bind_keys(cx);
            let bounds = Bounds::centered(None, size(px(980.0), px(740.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("remoteman shell preview".into()),
                        appears_transparent: true,
                        traffic_light_position: Some(point(px(16.0), px(18.0))),
                    }),
                    window_background: BackdropMode::FrostedGlass.window_background(),
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| {
                        cx.observe_window_appearance(window, |_, window, _| window.refresh()).detach();
                        ShellPreview::new(flavor, cx)
                    })
                },
            )
            .detach();
            cx.activate(true);
        });
    }
}
