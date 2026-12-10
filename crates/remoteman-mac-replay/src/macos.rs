use clap::Parser;
use gpui::{
    App, Bounds, Context, FocusHandle, FontWeight, KeyBinding, Rgba, TitlebarOptions,
    Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, actions, div, prelude::*, px,
    size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remoteman_ui::components::{BtnKind, clickable_btn};
use remoteman_ui::{AccentColor, BackdropMode, CustomThemeColors, Palette, ThemeFlavor};
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(about = "Play a Remoteman recording. ⌘B shows or hides the bar. Space pauses.")]
struct Options {
    clip: PathBuf,
    /// Start with the controls hidden. Click the picture to show them.
    #[arg(long)]
    hide_bar: bool,
    /// Play this many seconds of the recording (default: entire clip).
    #[arg(long, default_value_t = 0)]
    seconds: u32,
}

unsafe extern "C" {
    fn rm_attach(view: *mut c_void, path: *const c_char, seconds: u32, bar: bool) -> *mut c_char;
    fn rm_free_label(label: *mut c_char);
    fn rm_bar(shown: bool);
    fn rm_take_presentations() -> u32;
    fn rm_pause(paused: bool);
}
actions!(replay, [ToggleBar, TogglePlayback, CloseWindow]);

struct ReplayWindow {
    name: String,
    format: String,
    fps: f64,
    shown: bool,
    paused: bool,
    focus: FocusHandle,
}

impl ReplayWindow {
    fn toggle_bar(&mut self, cx: &mut Context<Self>) {
        self.shown = !self.shown;
        unsafe { rm_bar(self.shown) };
        cx.notify();
    }

    fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        unsafe { rm_pause(self.paused) };
        cx.notify();
    }
}

impl Render for ReplayWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::build(
            ThemeFlavor::Dark,
            AccentColor::Blue,
            BackdropMode::Solid,
            &CustomThemeColors::default(),
            window.appearance(),
        );
        let root = div()
            .id("session")
            .size_full()
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &ToggleBar, _, cx| v.toggle_bar(cx)))
            .on_action(cx.listener(|v, _: &TogglePlayback, _, cx| v.toggle_playback(cx)))
            .on_action(|_: &CloseWindow, w, _| w.remove_window());
        if !self.shown {
            return root.on_click(cx.listener(|v, _, _, cx| v.toggle_bar(cx)));
        }
        // Same 44-point translucent row as the upstream Linux session view.
        let bar = div()
            .w_full()
            .h(px(44.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .bg(Rgba {
                a: 0.92,
                ..p.modal_bg
            })
            .border_b_1()
            .border_color(p.border_strong)
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(self.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(11.5))
                    .text_color(p.subtext)
                    .child(format!("{} · {:.1} fps presented", self.format, self.fps)),
            )
            .child(clickable_btn(
                "playback",
                if self.paused { "Resume" } else { "Pause" },
                BtnKind::Secondary,
                true,
                &p,
                cx.listener(|v, _, _, cx| v.toggle_playback(cx)),
            ))
            .child(clickable_btn(
                "fullscreen",
                if window.is_fullscreen() {
                    "Leave Full Screen"
                } else {
                    "Full Screen"
                },
                BtnKind::Secondary,
                true,
                &p,
                |_, w, _| w.toggle_fullscreen(),
            ))
            .child(clickable_btn(
                "hide",
                "Hide bar  ⌘B",
                BtnKind::Secondary,
                true,
                &p,
                cx.listener(|v, _, _, cx| v.toggle_bar(cx)),
            ))
            .child(clickable_btn(
                "close",
                "Close replay",
                BtnKind::Danger,
                true,
                &p,
                |_, w, _| w.remove_window(),
            ));
        root.child(bar)
    }
}

pub fn run() {
    let opts = Options::parse();
    gpui_platform::application().run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-b", ToggleBar, None),
            KeyBinding::new("space", TogglePlayback, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
        ]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let screen = cx.primary_display().expect("display").bounds().size;
        let bounds = Bounds::centered(
            None,
            size(
                px(3344.).min(screen.width - px(64.)),
                px(1264.).min(screen.height - px(120.)),
            ),
            cx,
        );
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Remoteman · GPUI Replay".into()),
                    appears_transparent: false,
                    ..Default::default()
                }),
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            move |window, cx| {
                let RawWindowHandle::AppKit(handle) = window.window_handle().unwrap().as_raw()
                else {
                    panic!("AppKit view required")
                };
                let path =
                    CString::new(opts.clip.as_os_str().as_encoded_bytes()).expect("clip path");
                // The native side borrows GPUI's NSView only to attach a sibling on this UI thread.
                let label = unsafe {
                    rm_attach(
                        handle.ns_view.as_ptr(),
                        path.as_ptr(),
                        opts.seconds,
                        !opts.hide_bar,
                    )
                };
                if label.is_null() {
                    std::process::exit(2);
                }
                let format = unsafe { CStr::from_ptr(label) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { rm_free_label(label) };
                cx.activate(true);
                cx.new(|cx| {
                    cx.spawn(async move |this, cx| {
                        let mut sample = Instant::now();
                        loop {
                            cx.background_executor().timer(Duration::from_secs(1)).await;
                            let elapsed = sample.elapsed().as_secs_f64();
                            sample = Instant::now();
                            let count = unsafe { rm_take_presentations() };
                            if this
                                .update(cx, |v: &mut ReplayWindow, cx| {
                                    v.fps = f64::from(count) / elapsed;
                                    if v.shown {
                                        cx.notify();
                                    }
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                    let focus = cx.focus_handle();
                    focus.focus(window, cx);
                    ReplayWindow {
                        name: opts
                            .clip
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        format,
                        fps: 0.,
                        shown: !opts.hide_bar,
                        paused: false,
                        focus,
                    }
                })
            },
        );
        cx.spawn(async move |_| {
            opened.await.expect("open GPUI replay window");
        })
        .detach();
    });
}
