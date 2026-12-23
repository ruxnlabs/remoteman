//! What the Swift host says about itself (HostWindowBridge.swift), as it says it in JSON.

use std::ffi::{CStr, c_char, c_void};

use serde::Deserialize;

use crate::BRIDGE;

unsafe extern "C" {
    fn free(p: *mut c_void);
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Mac {
    pub name: String,
    pub version: String,
    pub sharing: bool,
    pub start_error: Option<String>,
    pub client: Option<Client>,
    /// What is going out now, in megabits a second (0: nothing measured).
    pub megabits_now: u32,
    pub pairing: bool,
    /// Seconds until pairing closes by itself.
    pub pairing_left: Option<u32>,
    pub paired_just_now: bool,
    pub pending: Option<Pending>,
    pub devices: Vec<Device>,
    pub clipboard: bool,
    pub files: bool,
    pub advertise: bool,
    pub speakers: bool,
    pub lock_on_leave: bool,
    pub second_device: usize,
    pub notify: bool,
    pub notify_note: String,
    /// Extra, main and only display: which a device may ask for.
    pub placements: Vec<bool>,
    pub default_placement: usize,
    /// The most this Mac sends, in megabits a second; 0 lets it choose.
    pub megabits: u32,
    pub ten_bit: bool,
    pub has444: bool,
    pub microphone: Installed,
    pub camera: Installed,
    pub open_at_login: bool,
    pub open_at_login_note: String,
    pub unattended: bool,
    pub unattended_stale: bool,
    pub unattended_note: String,
    pub login_window: bool,
    pub screen_recording: bool,
    pub accessibility: bool,
    /// The owner was sent to allow Screen Recording since the app opened.
    pub screen_recording_asked: bool,
    /// Newest first: what happened, and when and from where.
    pub connections: Vec<(String, String)>,
    /// What to enter on a device, and this Mac's other addresses.
    pub address: String,
    pub addresses: Vec<String>,
    pub fingerprint: String,
    pub port: String,
    /// A picture of the pairing code (PNG), while pairing is open.
    pub qr: Option<String>,
    /// In-app update state (Updater.swift).
    pub update: Option<UpdateInfo>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub mode: String,
    pub said: bool,
    pub state: String,
    pub words: String,
    pub newer: Option<String>,
    pub can_install: bool,
    pub why_not: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Client {
    pub name: String,
    /// Connected for so many seconds.
    pub seconds: u64,
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    pub placement: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Pending {
    pub name: String,
    pub fingerprint: String,
    pub code: String,
    pub seconds: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Device {
    pub name: String,
    pub fingerprint: String,
    pub connected: bool,
    pub input: bool,
    pub clipboard: bool,
    pub files: bool,
    pub sound: bool,
    pub mic: bool,
    pub camera: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Installed {
    pub installed: bool,
    /// What the last install or removal came to.
    pub note: String,
}

/// The host as Swift says it now; empty until Swift has connected.
pub fn read() -> Mac {
    let Some(bridge) = BRIDGE.with(|b| *b.borrow()) else { return Mac::default() };
    let raw = (bridge.snapshot)();
    if raw.is_null() {
        return Mac::default();
    }
    let mac = serde_json::from_slice(unsafe { CStr::from_ptr(raw) }.to_bytes()).unwrap_or_else(|e| {
        eprintln!("remoteman-host: the host's state couldn't be read: {e}");
        Mac::default()
    });
    unsafe { free(raw.cast()) };
    mac
}

/// Tells Swift what the owner did: `{"do": what, ...}`.
pub fn tell(what: serde_json::Value) {
    let Some(bridge) = BRIDGE.with(|b| *b.borrow()) else { return };
    let Ok(text) = std::ffi::CString::new(what.to_string()) else { return };
    (bridge.act)(text.as_ptr() as *const c_char);
}

/// Where a device's display goes, as the window says it.
pub const PLACES: [&str; 3] = ["Extra display", "Main display", "Only display"];

/// "42 min", "1 h 5 min", "under a minute".
pub fn length(seconds: u64) -> String {
    let minutes = seconds / 60;
    match minutes {
        0 => "under a minute".into(),
        1..60 => format!("{minutes} min"),
        _ if minutes.is_multiple_of(60) => format!("{} h", minutes / 60),
        _ => format!("{} h {} min", minutes / 60, minutes % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_swift_writes() {
        let mac: Mac = serde_json::from_str(r#"{"name":"Studio","sharing":true,"client":{"name":"iPad","seconds":65,"width":2732,"height":2048,"refresh":120,"placement":1},"devices":[{"name":"iPad","fingerprint":"ab","connected":true,"input":false}],"connections":[["iPad connected","10:15, 10.0.0.2"]],"placements":[true,false,true],"unknown":1}"#).unwrap();
        assert_eq!(mac.client.unwrap().placement, 1);
        assert!(!mac.devices[0].input);
        assert_eq!(mac.connections[0].0, "iPad connected");
        assert_eq!(mac.placements, [true, false, true]);
    }

    #[test]
    fn lengths() {
        assert_eq!(length(30), "under a minute");
        assert_eq!(length(42 * 60), "42 min");
        assert_eq!(length(120 * 60), "2 h");
        assert_eq!(length(65 * 60), "1 h 5 min");
    }
}
