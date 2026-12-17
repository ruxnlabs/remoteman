//! Input totals for the single lead connection. Only transitions and status
//! reads take the lock. A report contributes its class, never its contents.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Route {
    state: &'static str,
    active: Option<&'static str>,
    reason: Option<&'static str>,
}

const IDLE: Route = Route {
    state: "idle",
    active: None,
    reason: None,
};

static ROUTE: Mutex<Route> = Mutex::new(IDLE);
static HID_MOUSE: AtomicU64 = AtomicU64::new(0);
static HID_RELATIVE: AtomicU64 = AtomicU64::new(0);
static HID_KEYBOARD: AtomicU64 = AtomicU64::new(0);
static NATIVE_ROUTED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn reset() {
    // Keep a status read from straddling a change of connection.
    let mut route = ROUTE.lock().unwrap();
    *route = IDLE;
    HID_MOUSE.store(0, Relaxed);
    HID_RELATIVE.store(0, Relaxed);
    HID_KEYBOARD.store(0, Relaxed);
    NATIVE_ROUTED.store(0, Relaxed);
}

pub(crate) fn set(state: &'static str, active: Option<&'static str>, reason: Option<&'static str>) {
    *ROUTE.lock().unwrap() = Route {
        state,
        active,
        reason,
    };
}

pub(crate) fn report(id: u8) {
    let counter = match id {
        1 | 3 => &HID_MOUSE,
        4 => &HID_RELATIVE,
        2 | 5 => &HID_KEYBOARD,
        _ => return,
    };
    counter.fetch_add(1, Relaxed);
}

pub(crate) fn native() {
    NATIVE_ROUTED.fetch_add(1, Relaxed);
}

fn snapshot() -> (Route, u64, u64, u64, u64) {
    let route = ROUTE.lock().unwrap();
    let relative = HID_RELATIVE.load(Relaxed);
    (
        *route,
        HID_MOUSE.load(Relaxed) + relative,
        relative,
        HID_KEYBOARD.load(Relaxed),
        NATIVE_ROUTED.load(Relaxed),
    )
}

#[cfg(windows)]
pub(crate) fn json() -> serde_json::Value {
    use super::Mode;
    let requested = match super::mode() {
        Mode::SendInput => "sendinput",
        Mode::Lab => "lab",
        Mode::Desktop => "desktop",
    };
    let (route, hid_mouse, hid_relative, hid_keyboard, native_routed) = snapshot();
    serde_json::json!({
        "requested": requested,
        "active": route.active,
        "state": route.state,
        "reason": route.reason,
        "hid_mouse": hid_mouse,
        "hid_relative": hid_relative,
        "hid_keyboard": hid_keyboard,
        "native_routed": native_routed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_follow_the_connection_across_route_changes() {
        reset();
        assert_eq!(snapshot(), (IDLE, 0, 0, 0, 0));
        set("active", Some("hid-v2"), None);
        report(1);
        report(3);
        let active = Route {
            state: "active",
            active: Some("hid-v2"),
            reason: None,
        };
        assert_eq!(snapshot(), (active, 2, 0, 0, 0));
        set("active", Some("hid-v3"), None);
        report(4);
        assert_eq!(
            snapshot(),
            (
                Route {
                    active: Some("hid-v3"),
                    ..active
                },
                3,
                1,
                0,
                0
            )
        );
        report(2);
        report(0);
        report(255);
        set("fallback", Some("sendinput"), Some("unavailable"));
        native();
        let fallback = Route {
            state: "fallback",
            active: Some("sendinput"),
            reason: Some("unavailable"),
        };
        assert_eq!(snapshot(), (fallback, 3, 1, 1, 1));
        reset();
        assert_eq!(snapshot(), (IDLE, 0, 0, 0, 0));
    }

    #[cfg(windows)]
    #[test]
    fn status_exposes_only_the_route_and_totals() {
        let input = json();
        let fields = input.as_object().unwrap();
        let keys = [
            "requested",
            "active",
            "state",
            "reason",
            "hid_mouse",
            "hid_relative",
            "hid_keyboard",
            "native_routed",
        ];
        assert_eq!(fields.len(), keys.len());
        assert!(keys.iter().all(|key| fields.contains_key(*key)));
    }
}
