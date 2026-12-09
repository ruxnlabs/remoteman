//! The dialogs the state calls for, one at a time: pairing (the address, then the six-digit code
//! to compare, then the key), the second factor's code, forgetting a computer, editing its
//! address, and About. A dialog stays as long as the engine's state has it: its main button hands
//! what was typed to the engine, which says what came of it (waiting, a problem, the next
//! dialog, none); its other button, and Escape, cancel it.

use gpui::{AnyElement, ClickEvent, Context, FontWeight, IntoElement, ParentElement, Styled, Window, div, px};
use remoteman_ui::app_window::{button, caption, dialog as frame, switch, words};
use remoteman_ui::components::{BtnKind, notice_banner};
use remoteman_ui::{drive, text_input};
use serde_json::{Value, json};

use crate::view::{J, Viewer, cmd, pc};

/// What makes a dialog a new one: its kind and what it is waiting for, its problem and its code.
pub fn key(state: &Value) -> String {
    let d = state.o("dialog");
    if !d.is_object() {
        return String::new();
    }
    format!("{}|{}|{}|{}", d.s("kind"), d.s("waiting"), d.s("problem"), d.s("code"))
}

pub fn kind_of(key: &str) -> &str {
    key.split('|').next().unwrap_or("")
}

/// The dialog's main button: what was typed goes to the engine.
pub fn primary(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) {
    let d = v.state.o("dialog").clone();
    let command = match d.s("kind") {
        "pair" if d.s("waiting").is_empty() => cmd("pair-go", json!({"address": v.pair_input.read(cx).text().trim()})),
        "address" => cmd("address-go", json!({"address": v.address_input.read(cx).text().trim()})),
        "second-factor" => cmd("second-factor-go", json!({"code": v.password_input.read(cx).text().trim(), "remember": v.remember.unwrap_or(false)})),
        "paired" | "forget" => cmd("ok", Value::Null),
        "about" => cmd("cancel", Value::Null),
        _ => return,
    };
    v.command(&command, window, cx);
}

pub fn cancel(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) {
    v.command(&cmd("cancel", Value::Null), window, cx);
}

fn problem(d: &Value, p: &remoteman_ui::Palette) -> Option<AnyElement> {
    let said = d.s("problem");
    (!said.is_empty()).then(|| {
        drive::text(said);
        notice_banner(said, true, p).into_any_element()
    })
}

pub fn dialog(v: &mut Viewer, _window: &mut Window, cx: &mut Context<Viewer>) -> Option<AnyElement> {
    let d = v.state.o("dialog").clone();
    if !d.is_object() {
        return None;
    }
    let p = v.palette;
    let name = d.s("name").to_owned();
    let go = |label: &str, kind: BtnKind, enabled: bool, cx: &mut Context<Viewer>| button("dialog-primary", label, kind, enabled, &p, cx.listener(|v, _: &ClickEvent, window, cx| primary(v, window, cx)));
    let close = |label: &str, cx: &mut Context<Viewer>| button("dialog-cancel", label, BtnKind::Secondary, true, &p, cx.listener(|v, _: &ClickEvent, window, cx| cancel(v, window, cx)));
    Some(match d.s("kind") {
        "pair" => {
            let waiting = d.s("waiting").to_owned();
            let mut body: Vec<AnyElement> = vec![
                words("Put the other computer in pairing mode, then enter its address here.", &p),
                text_input::field(&v.pair_input, "Address", &p, cx).into_any_element(),
                caption("A name or an IP address. Add a colon and the port if it is not 7791.", &p),
            ];
            if !waiting.is_empty() {
                body.push(caption(&format!("Waiting for {waiting}…"), &p));
            }
            body.extend(problem(&d, &p));
            frame("Pair a computer", body, vec![close("Cancel", cx), go("Pair", BtnKind::Primary, waiting.is_empty(), cx)], &p)
        }
        "code" => {
            let code = d.s("code");
            let shown = if code.len() == 6 { format!("{} {}", &code[..3], &code[3..]) } else { code.to_owned() };
            let left = d.n("seconds") as i64;
            drive::text(&shown);
            let body = vec![
                words(&format!("Check that {name} shows the same code. If it shows a different one, cancel: something else answered at that address."), &p),
                div().w_full().py(px(14.0)).rounded(px(10.0)).bg(p.well_bg).flex().justify_center().text_size(px(40.0)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(shown).into_any_element(),
                div().w_full().flex().justify_center().child(caption(&format!("Pairing closes in {}:{:02}", left / 60, left % 60), &p)).into_any_element(),
                caption(&pc(&format!("Confirm it on {name}. After pairing, this PC and {name} keep each other's key. Nothing else has to be typed again.")), &p),
            ];
            frame(&format!("Pair with {name}?"), body, vec![close("Cancel", cx)], &p)
        }
        "second-factor" => {
            let flip = cx.entity().downgrade();
            let remember = switch("dont-ask", "Don't ask again on this device for 30 days", v.remember.unwrap_or(false), true, &p, move |on, _, cx| {
                let _ = flip.update(cx, |v, cx| {
                    v.remember = Some(on);
                    cx.notify();
                });
            });
            let mut body: Vec<AnyElement> = vec![
                words(&format!("Open your authenticator app and type the six digits it shows for {name}."), &p),
                div().w(px(200.0)).child(text_input::field(&v.password_input, "Code from the authenticator app", &p, cx)).into_any_element(),
                div().flex().items_center().justify_between().gap(px(12.0)).child(words("Don't ask again on this device for 30 days", &p)).child(remember).into_any_element(),
            ];
            body.extend(problem(&d, &p));
            frame("This computer asks for a code from your authenticator app", body, vec![close("Cancel", cx), go("Connect", BtnKind::Primary, true, cx)], &p)
        }
        "paired" => {
            let key = d.s("key").to_owned();
            drive::text(&key);
            let body = vec![
                words(&pc(&format!("This PC and {name} keep each other's key. Its key:")), &p),
                div().text_size(px(15.0)).font_family(remoteman_ui::theme::monospace_family()).text_color(p.text).child(key).into_any_element(),
            ];
            frame(&format!("Paired with {name}"), body, vec![close("Not now", cx), go("Connect", BtnKind::Primary, true, cx)], &p)
        }
        "forget" => frame(&format!("Forget {name}?"), vec![words(&pc("It has to be paired again before this PC can connect."), &p)], vec![close("Cancel", cx), go("Forget", BtnKind::Danger, true, cx)], &p),
        "address" => {
            let mut body: Vec<AnyElement> = vec![text_input::field(&v.address_input, "Address", &p, cx).into_any_element()];
            body.extend(problem(&d, &p));
            frame("Edit address", body, vec![close("Cancel", cx), go("Save", BtnKind::Primary, true, cx)], &p)
        }
        "about" => frame("remoteman", vec![words(&format!("Version {}\nSee and use another computer's screen from this one.", d.s("version")), &p)], vec![close("Close", cx)], &p),
        _ => return None,
    })
}
