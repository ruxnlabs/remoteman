use crate::desktop::Trial;
use crate::measurement::{Counts, Sample, State};
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::w;

const fn rgb(r: u32, g: u32, b: u32) -> COLORREF {
    COLORREF(r | g << 8 | b << 16)
}

const WHITE: COLORREF = rgb(245, 249, 255);
const MUTED: COLORREF = rgb(191, 210, 231);
const AMBER: COLORREF = rgb(255, 213, 116);
const GREEN: COLORREF = rgb(103, 241, 192);
const BLUE: COLORREF = rgb(128, 202, 255);

fn last(sample: Option<Sample>) -> String {
    match sample {
        Some(Sample {
            point: Some((x, y)),
            shift,
            ..
        }) => {
            format!("({x}, {y})   Umschalt {}", if shift { "an" } else { "aus" })
        }
        _ => "–".to_owned(),
    }
}

pub(super) enum Panel {
    Lab(State, (Counts, u32)),
    Desktop(Trial, u32, bool),
    Relative(crate::relative::Trial, u32, bool),
}

pub(super) fn draw(window: HWND, panel: Panel, stop: fn(&'static str)) {
    // SAFETY: WM_PAINT on the owning thread. The stock brush is borrowed.
    // Restore the original font before deleting each temporary one.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(window, &mut ps);
        let mut client = RECT::default();
        if dc.is_invalid() || GetClientRect(window, &mut client).is_err() {
            let _ = EndPaint(window, &ps);
            return stop("paint");
        }
        let (w, h) = (client.right, client.bottom);
        let unit = (w / 45).min(h / 27).clamp(12, 72);
        let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
        let fill = |left, top, right, bottom, color| {
            SetDCBrushColor(dc, color);
            FillRect(
                dc,
                &RECT {
                    left,
                    top,
                    right,
                    bottom,
                },
                brush,
            );
        };
        SetBkMode(dc, TRANSPARENT);
        let label = |x, y: i32, height: i32, color, text: &str| {
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let old = SelectObject(dc, font.into());
            SetTextColor(dc, color);
            let mut line: Vec<_> = text.encode_utf16().collect();
            let mut rect = RECT {
                left: x - w / 2,
                right: x + w / 2,
                top: y - height,
                bottom: y + height,
            };
            let drawn = DrawTextW(
                dc,
                &mut line,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let _ = SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            if drawn == 0 {
                stop("paint");
            }
        };
        let center = w / 2;
        fill(0, 0, w, h, rgb(15, 29, 49));
        let line = |percent, color, text: &str| label(center, h * percent / 100, unit, color, text);
        let (state, (counts, seconds)) = match panel {
            Panel::Lab(state, panel) => (state, panel),
            Panel::Relative(t, seconds, done) => {
                line(
                    7,
                    MUTED,
                    &format!("REMOTEMAN     /     Relative Maus     ·     {seconds} s"),
                );
                line(
                    18,
                    WHITE,
                    "1. Fenster im Desktopmodus anklicken. Spiele (relativ) wählen.",
                );
                line(
                    26,
                    WHITE,
                    "2. Maus still halten, einfangen, dann links klicken und loslassen.",
                );
                line(
                    34,
                    WHITE,
                    "3. In alle vier Richtungen bewegen, dann links ziehen und loslassen.",
                );
                line(41, MUTED, "Das Mausrad ist optional.");
                fill(0, h * 48 / 100, w, h * 69 / 100, rgb(28, 54, 82));
                let (color, hint) = if done {
                    (GREEN, "Geschafft · Alle Maustasten frei")
                } else if !t.matched() {
                    (AMBER, "Warte auf ersten Klick mit HID-Report 4")
                } else if !t.click_before_motion {
                    (AMBER, "Vor der ersten Bewegung links klicken und loslassen")
                } else {
                    (BLUE, "Erster Klick vor der Bewegung bestätigt")
                };
                label(center, h * 58 / 100, unit * 3 / 2, color, hint);
                line(
                    77,
                    WHITE,
                    &format!(
                        "← {}     → {}     ↑ {}     ↓ {}     Rad ↑ {}  ↓ {}",
                        t.left, t.right, t.up, t.down, t.wheel_up, t.wheel_down
                    ),
                );
                line(
                    86,
                    WHITE,
                    &format!("Klicks   {}       Ziehbewegungen   {}", t.clicks, t.drags),
                );
                line(94, MUTED, "Esc oder Fokuswechsel beendet den Test.");
                let _ = EndPaint(window, &ps);
                return;
            }
            Panel::Desktop(t, seconds, done) => {
                line(
                    7,
                    MUTED,
                    &format!("REMOTEMAN     /     Passiver Eingabetest     ·     {seconds} s"),
                );
                line(
                    18,
                    WHITE,
                    "1. Im Viewer einmal klicken, um die Maus einzufangen.",
                );
                line(
                    26,
                    if t.clicks < 2 { AMBER } else { GREEN },
                    "2. Hier zweimal links klicken.",
                );
                line(
                    34,
                    WHITE,
                    "3. Umschalt halten und mit der linken Maustaste kurz ziehen.",
                );
                line(41, WHITE, "Erst die Maustaste loslassen, dann Umschalt.");
                fill(0, h * 48 / 100, w, h * 69 / 100, rgb(28, 54, 82));
                let (color, hint) = if done {
                    (GREEN, "Geschafft · Maustaste und Umschalt frei")
                } else if t.clicks < 2 {
                    (BLUE, "Hier klicken")
                } else if t.awaiting_release() {
                    (AMBER, "Maustaste und dann Umschalt loslassen")
                } else {
                    (BLUE, "Hier mit Umschalt ziehen →")
                };
                label(center, h * 58 / 100, unit * 3 / 2, color, hint);
                line(
                    77,
                    WHITE,
                    &format!(
                        "Linke Maustaste   ↓ {}   ↑ {}         Umschalt   ↓ {}   ↑ {}",
                        t.button_down, t.button_up, t.shift_down, t.shift_up
                    ),
                );
                line(
                    86,
                    MUTED,
                    "Nur Zähler für linke Maustaste, Umschalt und Ziehen",
                );
                line(94, MUTED, "Esc oder Fokuswechsel beendet den Test.");
                let _ = EndPaint(window, &ps);
                return;
            }
        };
        let (color, status, hint) = match state {
            State::Prompt | State::Pressed => (
                AMBER,
                "Gesperrt",
                "Leertaste am Windows-PC drücken und loslassen",
            ),
            State::Ready(_) => (BLUE, "Freigegeben", "Warte auf den Remoteman-Host"),
            State::Active(_) => (
                GREEN,
                "Test aktiv",
                "Im Viewer klicken und ziehen · Nur Umschalt, A–Z und 0–9 testen",
            ),
            State::Stopped(_) => (AMBER, "Beendet", "Freigabe erloschen"),
        };
        fill(0, h * 31 / 100, w, h * 66 / 100, rgb(28, 54, 82));
        label(
            center,
            h / 20,
            unit * 4 / 5,
            MUTED,
            &format!("REMOTEMAN     /     HID-Messfenster     ·     {w} × {h} px"),
        );
        label(
            center,
            h * 13 / 100,
            unit * 3 / 2,
            color,
            &format!("{status}     ·     {seconds} s"),
        );
        label(center, h * 21 / 100, unit, WHITE, hint);
        label(
            center,
            h * 27 / 100,
            unit * 4 / 5,
            MUTED,
            "Esc am Windows-PC oder Fokuswechsel beendet den Test",
        );

        // The entire window is usable. The three crosses give known pixels
        // to aim at and remain stationary while the observed totals change.
        let y = h * 45 / 100;
        let d = (unit / 16).max(1);
        for x in [w / 6, center, w * 5 / 6] {
            fill(x - unit, y - d, x + unit + 1, y + d + 1, BLUE);
            fill(x - d, y - unit, x + d + 1, y + unit + 1, BLUE);
            label(x, h * 57 / 100, unit * 4 / 5, WHITE, &format!("({x}, {y})"));
        }
        label(
            center,
            h * 72 / 100,
            unit,
            WHITE,
            &format!(
                "Maus    ↓ {}   ↑ {}         Tastatur    ↓ {}   ↑ {}",
                counts.presses, counts.releases, counts.keys_down, counts.keys_up
            ),
        );
        label(
            center,
            h * 80 / 100,
            unit * 4 / 5,
            MUTED,
            &format!("Letzter Druck      {}", last(counts.press)),
        );
        label(
            center,
            h * 86 / 100,
            unit * 4 / 5,
            MUTED,
            &format!("Losgelassen      {}", last(counts.release)),
        );
        label(
            center,
            h * 94 / 100,
            unit * 4 / 5,
            if counts.shift { GREEN } else { MUTED },
            &format!(
                "Umschalt {}     ·     {} Wiederholungen     ·     Keine Texte oder Tastencodes",
                if counts.shift { "an" } else { "aus" },
                counts.repeats
            ),
        );
        let _ = EndPaint(window, &ps);
    }
}
