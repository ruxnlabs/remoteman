//! Hyprland's SDR white, for an HDR stream on an HDR screen.
//!
//! A picture said to be PQ is shown by KWin and Mutter with its SDR white on the screen's own.
//! Hyprland (0.57) shows its light as it is: a Mac's desktop, at 100 nits, stays at 100 beside
//! windows at whatever the monitor's rule puts SDR at (`sdr_max_luminance` times
//! `sdrbrightness`: 80 unless set, 250 on one desk), and the stream looks dim. Nothing in
//! Wayland says where that white is (the screen's description says 203 whatever the rule), so
//! it is asked of Hyprland itself, and the exporter moves the stream's light there
//! (`present::FIT`).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Once, OnceLock};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Where Hyprland shows SDR white on its HDR monitors, in nits; 0 while it isn't known, or
/// isn't Hyprland.
static WHITE: AtomicU32 = AtomicU32::new(0);

/// Hyprland's SDR white on an HDR monitor, in nits, if this desktop is Hyprland and the screen
/// the picture is on is in HDR. Asked every two seconds on a thread of its own (a monitor's
/// rule can change while a stream runs).
/// (REMOTEMAN_TEST_SDR_WHITE=NITS: taken as that on any desktop and screen, to try the placing
/// without Hyprland; with REMOTEMAN_TEST_PQ.)
pub fn sdr_white(screen_in_hdr: bool) -> Option<u32> {
    static TEST: OnceLock<Option<u32>> = OnceLock::new();
    if let Some(nits) = *TEST.get_or_init(|| std::env::var("REMOTEMAN_TEST_SDR_WHITE").ok()?.parse().ok().filter(|n| *n > 0)) {
        return Some(nits);
    }
    if !screen_in_hdr {
        return None;
    }
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        if socket().is_none() {
            return;
        }
        WHITE.store(ask().unwrap_or(0), Ordering::Relaxed);
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(2));
                WHITE.store(ask().unwrap_or(0), Ordering::Relaxed);
            }
        });
    });
    Some(WHITE.load(Ordering::Relaxed)).filter(|w| *w > 0)
}

/// Hyprland's request socket, if this session is one of its own. (The test scripts, which run
/// the viewer in a compositor of their own, set the signature to `none`.)
fn socket() -> Option<std::path::PathBuf> {
    let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok().filter(|s| !s.is_empty() && s != "none")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(std::path::Path::new(&runtime).join("hypr").join(signature).join(".socket.sock"))
}

fn ask() -> Option<u32> {
    let mut stream = UnixStream::connect(socket()?).ok()?;
    stream.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    stream.set_write_timeout(Some(Duration::from_millis(500))).ok()?;
    stream.write_all(b"j/monitors").ok()?;
    let mut text = String::new();
    stream.read_to_string(&mut text).ok()?;
    white_of(&text)
}

/// SDR white from `hyprctl -j monitors`: the monitors in HDR, the focused one's if they differ.
fn white_of(monitors: &str) -> Option<u32> {
    let list: serde_json::Value = serde_json::from_str(monitors).ok()?;
    let mut whites = list.as_array()?.iter().filter_map(|m| {
        if !m["colorManagementPreset"].as_str()?.starts_with("hdr") {
            return None;
        }
        let top = m["sdrMaxLuminance"].as_f64().filter(|v| *v > 0.0).unwrap_or(80.0);
        let times = m["sdrBrightness"].as_f64().filter(|v| *v > 0.0).unwrap_or(1.0);
        Some(((top * times).round().clamp(1.0, 10_000.0) as u32, m["focused"].as_bool().unwrap_or(false)))
    });
    let first = whites.next()?;
    if first.1 {
        return Some(first.0);
    }
    Some(whites.find(|w| w.1).unwrap_or(first).0)
}

#[cfg(test)]
mod tests {
    use super::white_of;

    #[test]
    fn white_is_the_rule_s_top_times_its_brightness() {
        let one = r#"[{"name":"DP-6","focused":true,"colorManagementPreset":"hdr","sdrBrightness":2,"sdrMaxLuminance":80}]"#;
        assert_eq!(white_of(one), Some(160));
        let set = r#"[{"focused":true,"colorManagementPreset":"hdr","sdrBrightness":1,"sdrMaxLuminance":250}]"#;
        assert_eq!(white_of(set), Some(250));
    }

    #[test]
    fn the_focused_hdr_monitor_s_when_they_differ_and_none_without_hdr() {
        let two = r#"[{"focused":false,"colorManagementPreset":"hdr","sdrBrightness":1,"sdrMaxLuminance":250},
                      {"focused":false,"colorManagementPreset":"srgb","sdrBrightness":1,"sdrMaxLuminance":80},
                      {"focused":true,"colorManagementPreset":"hdredid","sdrBrightness":1.5,"sdrMaxLuminance":200}]"#;
        assert_eq!(white_of(two), Some(300));
        let sdr = r#"[{"focused":true,"colorManagementPreset":"srgb","sdrBrightness":1,"sdrMaxLuminance":80}]"#;
        assert_eq!(white_of(sdr), None);
        assert_eq!(white_of("not json"), None);
    }
}
