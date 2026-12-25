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

use crate::localized_format;
use crate::view::{J, Viewer, cmd, pc, label};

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

fn pair_command(what: &str, v: &Viewer, cx: &Context<Viewer>) -> Value {
    let address = v.pair_input.read(cx).text().trim();
    let fp = v.relay.pair_fp.read(cx).text().trim();
    #[cfg(target_os = "macos")]
    let mut fields = json!({"address": address, "name": v.pair_name_input.read(cx).text().trim()});
    #[cfg(not(target_os = "macos"))]
    let mut fields = json!({"address": address});
    if !fp.is_empty() {
        fields["fingerprint"] = Value::String(fp.to_owned());
    }
    cmd(what, fields)
}

/// The dialog's main button: what was typed goes to the engine.
pub fn primary(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) {
    let d = v.state.o("dialog").clone();
    let command = match d.s("kind") {
        "pair" if d.s("waiting").is_empty() => pair_command("pair-go", v, cx),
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
    let go = |title: &str, kind: BtnKind, enabled: bool, cx: &mut Context<Viewer>| button("dialog-primary", title, kind, enabled, &p, cx.listener(|v, _: &ClickEvent, window, cx| primary(v, window, cx)));
    let close = |title: &str, cx: &mut Context<Viewer>| button("dialog-cancel", title, BtnKind::Secondary, true, &p, cx.listener(|v, _: &ClickEvent, window, cx| cancel(v, window, cx)));
    Some(match d.s("kind") {
        "pair" => {
            let waiting = d.s("waiting").to_owned();
            let mut body: Vec<AnyElement> = vec![
                words(label("Put the other computer in pairing mode, then enter its address here.", "Zum sofortigen Koppeln muss die Kopplung auf dem Computer aktiviert sein."), &p),
                text_input::field(&v.pair_input, label("Address", "Adresse"), &p, cx).into_any_element(),
                caption(label("A name or an IP address. Add a colon and the port if it is not 7791.", "Hostname oder IP-Adresse. Gib einen vom Standardport 7791 abweichenden Port nach einem Doppelpunkt an."), &p),
                text_input::field(&v.relay.pair_fp, label("Host key (optional, for WAN)", "Host-Schlüssel (optional, für WAN)"), &p, cx).into_any_element(),
            ];
            #[cfg(target_os = "macos")]
            body.push(text_input::field(&v.pair_name_input, label("Display name (optional)", "Anzeigename (optional)"), &p, cx).into_any_element());
            if !waiting.is_empty() {
                body.push(caption(&localized_format!("Waiting for {waiting}…", "Warte auf {waiting} …"), &p));
            }
            body.extend(problem(&d, &p));
            let mut buttons = vec![close(label("Cancel", "Abbrechen"), cx)];
            if cfg!(target_os = "macos") {
                buttons.push(button("pair-save", label("Save without pairing", "Nur speichern"), BtnKind::Secondary, waiting.is_empty(), &p,
                    cx.listener(|v, _: &ClickEvent, window, cx| {
                        let command = pair_command("pair-save", v, cx);
                        v.command(&command, window, cx);
                    })));
            }
            buttons.push(go(label("Pair", "Koppeln"), BtnKind::Primary, waiting.is_empty(), cx));
            frame(if cfg!(target_os = "macos") { label("Pair a computer", "Computer koppeln") } else { "Pair a computer" }, body, buttons, &p)
        }
        "code" => {
            let code = d.s("code");
            let shown = if code.len() == 6 { format!("{} {}", &code[..3], &code[3..]) } else { code.to_owned() };
            let left = d.n("seconds") as i64;
            drive::text(&shown);
            let mut body = vec![
                words(&if crate::uses_german() { format!("Vergleiche den Code auf {name}. Bei einem anderen Code die Kopplung abbrechen.") } else { format!("Check that {name} shows the same code. If it shows a different one, cancel: something else answered at that address.") }, &p),
                div().w_full().py(px(14.0)).rounded(px(10.0)).bg(p.well_bg).flex().justify_center().text_size(px(40.0)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(shown).into_any_element(),

                caption(&if crate::uses_german() { format!("Die Kopplung auf {name} bestätigen.") } else { format!("Confirm it on {name}. {} and {name} keep each other's key. Nothing else has to be typed again.", pc("After pairing, this PC")) }, &p),
            ];
            if d.get("seconds").is_some() { body.insert(2, div().w_full().flex().justify_center().child(caption(&localized_format!("Pairing closes in {}:{:02}", "Kopplung endet in {}:{:02}", left / 60, left % 60), &p)).into_any_element()); }
            frame(&if crate::uses_german() { format!("Mit {name} koppeln?") } else { format!("Pair with {name}?") }, body, vec![close(label("Cancel", "Abbrechen"), cx)], &p)
        }
        "second-factor" => {
            let flip = cx.entity().downgrade();
            let remember = switch("dont-ask", label("Don't ask again on this device for 30 days", "Diesem Gerät 30 Tage vertrauen"), v.remember.unwrap_or(false), true, &p, move |on, _, cx| {
                let _ = flip.update(cx, |v, cx| {
                    v.remember = Some(on);
                    cx.notify();
                });
            });
            let mut body: Vec<AnyElement> = vec![
                words(&if crate::uses_german() { format!("Gib den sechsstelligen Code für {name} aus deiner Authenticator-App ein.") } else { format!("Open your authenticator app and type the six digits it shows for {name}.") }, &p),
                div().w(px(200.0)).child(text_input::field(&v.password_input, label("Code from the authenticator app", "Code aus der Authenticator-App"), &p, cx)).into_any_element(),
                div().flex().items_center().justify_between().gap(px(12.0)).child(words(label("Don't ask again on this device for 30 days", "Diesem Gerät 30 Tage vertrauen"), &p)).child(remember).into_any_element(),
            ];
            body.extend(problem(&d, &p));
            frame(label("This computer asks for a code from your authenticator app", "Zweiter Faktor"), body, vec![close(label("Cancel", "Abbrechen"), cx), go(label("Connect", "Verbinden"), BtnKind::Primary, true, cx)], &p)
        }
        "paired" => {
            let key = d.s("key").to_owned();
            drive::text(&key);
            let body = vec![
                words(&if crate::uses_german() { format!("Die Schlüssel wurden auf beiden Geräten gespeichert. Schlüssel von {name}:") } else { format!("{} and {name} keep each other's key. Its key:", pc("This PC")) }, &p),
                div().text_size(px(15.0)).font_family(remoteman_ui::theme::monospace_family()).text_color(p.text).child(key).into_any_element(),
            ];
            frame(&localized_format!("Paired with {name}", "Mit {name} gekoppelt"), body, vec![close(label("Not now", "Später"), cx), go(label("Connect", "Verbinden"), BtnKind::Primary, true, cx)], &p)
        }
        "forget" => frame(&if crate::uses_german() { format!("{name} entfernen?") } else { format!("Forget {name}?") }, vec![words(&pc(label("It has to be paired again before this PC can connect.", "Für die nächste Verbindung ist eine neue Kopplung erforderlich.")), &p)], vec![close(label("Cancel", "Abbrechen"), cx), go(label("Forget", "Entfernen"), BtnKind::Danger, true, cx)], &p),
        "address" => {
            let mut body: Vec<AnyElement> = vec![text_input::field(&v.address_input, label("Address", "Adresse"), &p, cx).into_any_element()];
            body.extend(problem(&d, &p));
            frame(label("Edit address", "Adresse bearbeiten"), body, vec![close(label("Cancel", "Abbrechen"), cx), go(label("Save", "Speichern"), BtnKind::Primary, true, cx)], &p)
        }
        "about" => {
            let ver = if d.s("version").is_empty() { env!("CARGO_PKG_VERSION") } else { d.s("version") };
            frame("remoteman", vec![words(&localized_format!("Version {}\nSee and use another computer's screen from this one.", "Version {}\nDen Bildschirm eines Computers auf diesem Gerät anzeigen und steuern.", ver), &p)], vec![close(label("Close", "Schließen"), cx)], &p)
        }
        _ => return None,
    })
}
