use gpui::{
    App, ClickEvent, Context, CursorStyle, Div, FontWeight, InteractiveElement, ParentElement,
    PathBuilder, Rgba, Stateful, StatefulInteractiveElement, Styled, Window, canvas, div, point,
    prelude::FluentBuilder, px,
};
use remoteman_ui::{Palette, app_window::SIDEBAR_WIDTH, drive};
use serde_json::Value;

use crate::view::{J, Viewer, cmd, label};

pub(crate) fn launcher(v: &Viewer, settings: bool, cx: &Context<Viewer>) -> Div {
    let p = v.palette;
    let collapsed = v.sidebar_collapsed;
    let toggle_label = if collapsed {
        label("Show sidebar", "Seitenleiste einblenden")
    } else {
        label("Collapse sidebar", "Seitenleiste einklappen")
    };
    let toggle = button(
        "nav-toggle",
        toggle_label,
        Icon::Toggle { collapsed },
        false,
        false,
        p,
        cx.listener(|v, _: &ClickEvent, _, cx| {
            v.sidebar_collapsed = !v.sidebar_collapsed;
            cx.notify();
        }),
    );
    let machines = button(
        "nav-computers",
        label("Virtual Machines", "Virtuelle Maschinen"),
        Icon::Machines,
        !collapsed,
        !settings,
        p,
        cx.listener(move |v, _: &ClickEvent, window, cx| {
            let action = if settings {
                "computers"
            } else {
                match v.state.o("screen").s("kind") {
                    "" | "computers" => return,
                    "connecting" => "cancel-connect",
                    _ => "back",
                }
            };
            v.command(&cmd(action, Value::Null), window, cx);
        }),
    );
    let nearby = button(
        "nav-nearby",
        label("Nearby", "In der Nähe"),
        Icon::Nearby,
        !collapsed,
        false,
        p,
        Viewer::act(cx, "open-nearby", Value::Null),
    );
    let update = button(
        "nav-check-update",
        label("Check for Updates", "Nach Updates suchen"),
        Icon::Refresh,
        !collapsed,
        false,
        p,
        Viewer::act(cx, "check-update", Value::Null),
    );
    let preferences = button(
        "nav-settings",
        label("Settings", "Einstellungen"),
        Icon::Settings,
        !collapsed,
        settings,
        p,
        Viewer::act(cx, "settings", Value::Null),
    );
    let about = button(
        "about",
        label("About Remoteman", "Über Remoteman"),
        Icon::About,
        !collapsed,
        false,
        p,
        Viewer::act(cx, "about", Value::Null),
    );

    div()
        .w(px(if collapsed { 80.0 } else { SIDEBAR_WIDTH }))
        .h_full()
        .flex_shrink_0()
        .bg(p.sidebar_bg)
        .border_r_1()
        .border_color(p.border)
        .px(px(8.0))
        .pt(px(36.0))
        .pb(px(10.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(toggle.w(px(39.0)).mb(px(6.0)))
        .child(machines)
        .child(nearby)
        .child(div().flex_1())
        .child(update)
        .child(preferences)
        .child(about)
}

fn button(
    id: &'static str,
    label: &'static str,
    icon: Icon,
    show_label: bool,
    selected: bool,
    p: Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let press = drive::pressable(label, true, on_click);
    let icon_color = if selected { p.accent } else { p.subtext };
    div()
        .id(id)
        .h(px(36.0))
        .flex_shrink_0()
        .w_full()
        .rounded(px(9.0))
        .border_1()
        .border_color(if selected {
            p.accent
        } else {
            gpui::rgba(0x00000000)
        })
        .when(selected, |row| row.bg(p.accent_bg))
        .when(!selected, |row| {
            row.hover(move |style| style.bg(p.hover_bg))
        })
        .cursor(CursorStyle::PointingHand)
        .on_click(move |event, window, cx| press(event, window, cx))
        .flex()
        .items_center()
        .when(!show_label, |row| row.justify_center())
        .when(show_label, |row| {
            row.pl(px(10.0))
                .gap(px(10.0))
                .text_size(px(13.0))
                .text_color(if selected { p.text } else { p.subtext })
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
        })
        .child(icon.draw(icon_color))
        .when(show_label, |row| row.child(label))
}

enum Icon {
    Toggle { collapsed: bool },
    Machines,
    Nearby,
    About,
    Refresh,
    Settings,
}

impl Icon {
    fn draw(self, color: Rgba) -> Div {
        div().size(px(16.0)).flex_shrink_0().child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let center = bounds.center();
                    let at = |x, y| point(center.x + px(x), center.y + px(y));
                    let radius = |r| point(px(r), px(r));
                    let mut path = PathBuilder::stroke(px(1.25));
                    match self {
                        Self::Toggle { collapsed } => {
                            path.add_polygon(
                                &[at(-7.0, -5.0), at(7.0, -5.0), at(7.0, 5.0), at(-7.0, 5.0)],
                                true,
                            );
                            path.move_to(at(-3.0, -5.0));
                            path.line_to(at(-3.0, 5.0));
                            let direction = if collapsed { 1.0 } else { -1.0 };
                            path.add_polygon(
                                &[
                                    at(2.0 - direction, -2.0),
                                    at(2.0 + direction, 0.0),
                                    at(2.0 - direction, 2.0),
                                ],
                                false,
                            );
                        }
                        Self::Machines => {
                            path.add_polygon(
                                &[at(-7.0, -5.0), at(7.0, -5.0), at(7.0, 3.0), at(-7.0, 3.0)],
                                true,
                            );
                            path.move_to(at(0.0, 3.0));
                            path.line_to(at(0.0, 6.0));
                            path.move_to(at(-3.0, 6.0));
                            path.line_to(at(3.0, 6.0));
                        }
                        Self::Nearby => {
                            path.move_to(at(6.5, 0.0));
                            path.arc_to(radius(6.5), px(0.0), false, true, at(-6.5, 0.0));
                            path.arc_to(radius(6.5), px(0.0), false, true, at(6.5, 0.0));
                            path.move_to(at(0.0, 0.0));
                            path.line_to(at(4.6, -4.6));
                            window.paint_quad(
                                gpui::fill(
                                    gpui::Bounds::from_corners(at(-3.9, 1.5), at(-1.5, 3.9)),
                                    color,
                                )
                                .corner_radii(px(1.2)),
                            );
                        }
                        Self::About => {
                            path.move_to(at(6.5, 0.0));
                            path.arc_to(radius(6.5), px(0.0), false, true, at(-6.5, 0.0));
                            path.arc_to(radius(6.5), px(0.0), false, true, at(6.5, 0.0));
                            path.move_to(at(0.0, -0.5));
                            path.line_to(at(0.0, 3.25));
                            path.move_to(at(0.0, -3.25));
                            path.line_to(at(0.0, -2.25));
                        }
                        Self::Refresh => {
                            path.move_to(at(5.5, -2.8));
                            path.arc_to(radius(6.1), px(0.0), true, false, at(5.5, 2.8));
                            path.add_polygon(&[at(1.4, -2.8), at(5.5, -2.8), at(5.5, -6.9)], false);
                        }
                        Self::Settings => {
                            let teeth: Vec<_> = (0..24)
                                .map(|i| {
                                    let angle = i as f32 * std::f32::consts::TAU / 24.0;
                                    let tooth_radius = [6.8, 6.8, 5.0, 5.0][i % 4];
                                    at(angle.cos() * tooth_radius, angle.sin() * tooth_radius)
                                })
                                .collect();
                            path.add_polygon(&teeth, true);
                            path.move_to(at(2.0, 0.0));
                            path.arc_to(radius(2.0), px(0.0), false, true, at(-2.0, 0.0));
                            path.arc_to(radius(2.0), px(0.0), false, true, at(2.0, 0.0));
                        }
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                },
            )
            .size_full(),
        )
    }
}
