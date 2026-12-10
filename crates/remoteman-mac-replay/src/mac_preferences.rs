// Adapt the shared launcher's choice indices to the values consumed by the Mac
// session and by the existing Mac-specific preference window.
use crate::settings;
use remoteman_viewer_app::{J, label};
use serde_json::{Value, json};

struct Choice {
    name: &'static str,
    key: &'static str,
    field: &'static str,
    entries: &'static [settings::ChoiceEntry],
}

const GLOBAL: &[Choice] = &[
    Choice {
        name: "theme",
        key: "look.theme",
        field: "theme",
        entries: &[("system", "System", "System"), ("light", "Light", "Hell"), ("dark", "Dark", "Dunkel")],
    },
    Choice {
        name: "backdrop",
        key: "look.backdrop",
        field: "backdrop",
        entries: &[("frosted", "Frosted glass", "Milchglas"), ("subtle", "Subtle", "Dezent"), ("solid", "Solid", "Deckend")],
    },
    Choice {
        name: "accent",
        key: "look.accent",
        field: "accent",
        entries: &[("blue", "Blue", "Blau"), ("mauve", "Mauve", "Mauve"), ("lavender", "Lavender", "Lavendel")],
    },
    Choice {
        name: "mac-command",
        key: "input.commandSends",
        field: "mac_command",
        entries: &[("super", "Super / Windows", "Super / Windows"), ("ctrl", "Ctrl", "Strg")],
    },
    Choice {
        name: "mac-control",
        key: "input.controlSends",
        field: "mac_control",
        entries: &[("ctrl", "Ctrl", "Strg"), ("super", "Super / Windows", "Super / Windows")],
    },
    Choice {
        name: "controls",
        key: "windowControls",
        field: "controls",
        entries: &[
            ("slideIn", "At the top edge", "Am oberen Bildrand"),
            ("titleBar", "Always visible", "Immer sichtbar"),
        ],
    },
    Choice {
        name: "default-quality",
        key: settings::PROFILE,
        field: "default_quality",
        entries: settings::GLOBAL_PROFILES,
    },
    Choice {
        name: "pointer",
        key: "input.pointerCaptured",
        field: "pointer",
        entries: &[("false", "Free pointer", "Freier Zeiger"), ("true", "Captured pointer", "Eingefangener Zeiger")],
    },
    Choice {
        name: "scroll",
        key: "input.naturalScroll",
        field: "scroll",
        entries: &[("true", "Same as this Mac", "Wie auf dem Mac"), ("false", "Reversed", "Umgekehrt")],
    },
];

const COMPUTER: &[Choice] = &[
    Choice {
        name: "placement",
        key: "placement",
        field: "placement",
        entries: &[
            ("extend", "Additional display", "Zusatzbildschirm"),
            ("main", "Main display", "Hauptbildschirm"),
            ("only", "Only display", "Einziger Bildschirm"),
            ("mirror", "Mirror main display", "Hauptmonitor spiegeln"),
        ],
    },
    Choice {
        name: "way-in",
        key: "attach",
        field: "way_in",
        entries: &[("false", "Automatic", "Automatisch"), ("true", "Existing session only", "Nur laufende Sitzung")],
    },
    Choice {
        name: "size",
        key: "size",
        field: "size",
        entries: &[
            ("0", "Window size when connecting", "Fenstergröße bei Verbindung"),
            ("-1", "Follow window size", "Fenstergröße folgen"),
            ("1440", "Up to 1440 lines", "Bis 1440 Zeilen"),
            ("1080", "Up to 1080 lines", "Bis 1080 Zeilen"),
        ],
    },
    Choice {
        name: "side",
        key: "side",
        field: "side",
        entries: &[
            ("0", "Right", "Rechts"),
            ("1", "Left", "Links"),
            ("2", "Above", "Oben"),
            ("3", "Below", "Unten"),
        ],
    },
    Choice {
        name: "quality",
        key: "quality",
        field: "quality",
        entries: settings::COMPUTER_PROFILES,
    },
    Choice {
        name: "bitrate",
        key: "bitrate",
        field: "bitrate",
        entries: &[
            ("0", "Automatic", "Automatisch"),
            ("20", "20 Mbit/s", "20 Mbit/s"),
            ("50", "50 Mbit/s", "50 Mbit/s"),
            ("100", "100 Mbit/s", "100 Mbit/s"),
            ("150", "150 Mbit/s", "150 Mbit/s"),
            ("300", "300 Mbit/s", "300 Mbit/s"),
            ("500", "500 Mbit/s", "500 Mbit/s"),
        ],
    },
];

pub(crate) fn computer_choices(key: &str) -> &'static [settings::ChoiceEntry] {
    COMPUTER.iter().find(|choice| choice.key == key).expect("known computer setting").entries
}

const FLAGS: &[(&str, &str, &str)] = &[
    ("shortcuts", "shortcuts", "input.systemShortcuts"),
    ("match-refresh", "match_refresh", "picture.fullRefresh"),
    ("hdr", "hdr", "picture.hdr"),
    ("sound", "sound", "sound.default"),
    ("clipboard", "clipboard", "clipboard.default"),
    ("start-fullscreen", "fullscreen", "gpui.startFullscreen"),
];

fn options(choices: &Choice, value: &str) -> Value {
    json!({"at":choices.entries.iter().position(|(key,_,_)| *key == value).unwrap_or(0),
        "items":choices.entries.iter().map(|(_,en,de)| json!({"text":label(en, de)})).collect::<Vec<_>>()})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_indices_round_trip_in_both_launcher_menus() {
        let global = GLOBAL.iter().find(|c| c.name == "default-quality").unwrap();
        let host = COMPUTER.iter().find(|c| c.name == "quality").unwrap();
        for value in ["desktop", "latency", "balanced", "best", "games"] {
            let prefs = json!({"values": {settings::PROFILE: value}, "computers": [{"id":"test","quality":value}]});
            let mut state =
                json!({"screen":{"address":"test"},"computers":[{"id":"test","address":"test"}]});
            fill(&mut state, &prefs);
            for (choice, menu) in [
                (global, &state["settings"]["default_quality"]),
                (host, &state["computer"]["quality"]),
            ] {
                let i = menu["at"].as_u64().unwrap() as usize;
                assert_eq!(choice.entries[i].0, value);
                assert_eq!(menu["items"][i]["text"], label(choice.entries[i].1, choice.entries[i].2));
            }
        }
        assert_eq!(host.entries[0].0, "default");
    }
}

fn host<'a>(prefs: &'a Value, id: &str) -> &'a Value {
    prefs
        .a("computers")
        .iter()
        .find(|c| c.s("id") == id)
        .unwrap_or(&Value::Null)
}

fn screens(prefs: &Value, current: &str) -> Vec<String> {
    let mut list = vec![String::new()];
    list.extend(
        prefs
            .a("screens")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    if !list.iter().any(|s| s == current) {
        list.push(current.to_owned());
    }
    list
}

pub(super) fn fill(state: &mut Value, prefs: &Value) {
    let values = prefs.o("values");
    let mut s = json!({"folder":prefs["folder"]});
    for choice in GLOBAL {
        s[choice.field] = options(choice, values.s(choice.key));
    }
    for (_, field, key) in FLAGS {
        s[*field] = (values.s(key) == "true").into();
    }
    // The launcher reads its look from here, as from the Windows and Linux engines.
    s["look"] = json!({"theme": values.s("look.theme"), "backdrop": values.s("look.backdrop"), "accent": values.s("look.accent")});
    let address = state.o("screen").s("address").to_owned();
    for c in state["computers"].as_array_mut().into_iter().flatten() {
        let h = host(prefs, c.s("id"));
        c["sound"] = h["sound"].clone();
        c["clipboard"] = h["clipboard"].clone();
    }
    let id = state
        .a("computers")
        .iter()
        .find(|c| c.s("address") == address)
        .map(|c| c.s("id"))
        .unwrap_or("");
    let h = host(prefs, id);
    let mut computer = json!({});
    if h.is_object() {
        for choice in COMPUTER {
            let item = &h[if choice.key == "attach" {
                "attachOnly"
            } else {
                choice.key
            }];
            let value = item
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| item.to_string());
            computer[choice.field] = options(choice, &value);
        }
        let display = h.s("screen");
        let choices = screens(prefs, display);
        computer["mac_screen"] = json!({"at":choices.iter().position(|s| s == display),
            "items":choices.iter().map(|s| json!({"text": if s.is_empty() {label("Current window", "Aktuelles Fenster")} else { s.as_str() }})).collect::<Vec<_>>()});
    }
    state["features"] = json!({"refresh_choice":true,"hdr":true,"pointer_capture":true,
        "scroll_direction":true,"sound":true,"clipboard":true,"files":true,"way_in":true,
        "follow_window":true,"second_display":true,"wake":h.b("canWake"),"mac_settings":true,
        "system_shortcuts":true});
    state["settings"] = s;
    state["computer"] = computer;
}

pub(super) fn write(v: &Value, machines: &Value, prefs: &Value) -> Result<(), String> {
    let invalid = || label("This setting is unavailable.", "Diese Einstellung ist nicht verfügbar.").to_owned();
    let address = v.s("address");
    let id = if address.is_empty() {
        None
    } else {
        Some(
            machines
                .a("computers")
                .iter()
                .find(|c| c.s("address") == address)
                .ok_or(label("This computer is no longer in the list.", "Dieser Computer ist nicht mehr in der Liste."))?
                .s("id"),
        )
    };
    let h = host(prefs, id.unwrap_or(""));
    let save = |key: &str, value: &str| match settings::store(id, key, value) {
        Some(why) => Err(why),
        None => Ok(()),
    };
    if v.s("do") == "choose" {
        let index = v["index"].as_u64().ok_or_else(invalid)? as usize;
        if id.is_some() && v.s("choice") == "mac-screen" {
            let choices = screens(prefs, h.s("screen"));
            return save("screen", choices.get(index).ok_or_else(invalid)?);
        }
        let choices = if id.is_some() { COMPUTER } else { GLOBAL };
        let choice = choices
            .iter()
            .find(|c| c.name == v.s("choice"))
            .ok_or_else(invalid)?;
        return save(choice.key, choice.entries.get(index).ok_or_else(invalid)?.0);
    }
    let flag = match v.s("do") {
        "toggle" => v.s("flag"),
        "set" => v.s("what"),
        other => other,
    };
    let (key, on) = if id.is_some() {
        if !matches!(flag, "sound" | "clipboard" | "wake") {
            return Err(invalid());
        }
        (flag, h.b(flag))
    } else {
        let (_, _, key) = FLAGS
            .iter()
            .find(|(name, _, _)| *name == flag)
            .ok_or_else(invalid)?;
        (*key, prefs.o("values").s(key) == "true")
    };
    save(key, if on { "false" } else { "true" })
}
