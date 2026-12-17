//! Hyprland's monitors, through its own control socket (what `hyprctl` talks to): making a
//! headless monitor for a client, giving it a mode, scale and place, and listing the monitors.
//! Checked against Hyprland 0.57.2.
//!
//! What Hyprland does, as seen on 0.57.2:
//! - `output create headless NAME` makes a monitor of that name (1920 by 1080, 60 Hz, scale
//!   picked by Hyprland), and `output remove NAME` takes it away. It stays until removed, even if
//!   the program that made it dies: ours carry this process's id in their names, so a later host
//!   can tell its own from those a dead one left.
//! - A monitor's mode, place and scale are set with a monitor rule. A Lua config (0.57 reads
//!   `hyprland.lua` first) takes `eval hl.monitor({ ... })`; a `hyprland.conf` takes
//!   `keyword monitor NAME,MODE,POS,SCALE`. Both are tried.
//! - Places are in the desktop's units (pixels divided by the scale); sizes in `j/monitors` are
//!   the mode's pixels.
//! - Hyprland has no main monitor: the one at the desktop's origin is taken as the computer's
//!   own main one.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Where this session's Hyprland listens, if this is a Hyprland session.
pub fn socket() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let base = runtime.join("hypr");
    let at = |sig: &std::ffi::OsStr| [base.join(sig).join(".socket.sock"), PathBuf::from("/tmp/hypr").join(sig).join(".socket.sock")].into_iter().find(|p| p.exists());
    if let Some(sig) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
        return at(&sig);
    }
    // Started without Hyprland's variables: the instance on this session's Wayland display
    // (its lock file says which), else the only one there is.
    let display = std::env::var("WAYLAND_DISPLAY").ok();
    let mut live: Vec<(std::time::SystemTime, PathBuf, Option<String>)> = Vec::new();
    for dir in std::fs::read_dir(&base).ok()?.flatten() {
        let lock = std::fs::read_to_string(dir.path().join("hyprland.lock")).ok();
        let Some(pid) = lock.as_deref().and_then(|l| l.lines().next()).and_then(|p| p.trim().parse::<i32>().ok()) else { continue };
        // SAFETY: signal 0 only asks whether the process is there.
        if unsafe { libc::kill(pid, 0) } != 0 {
            continue;
        }
        let shown = lock.as_deref().and_then(|l| l.lines().nth(1)).map(str::to_owned);
        if let Some(sock) = at(&dir.file_name()) {
            live.push((dir.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), sock, shown));
        }
    }
    if let Some(d) = display {
        if let Some((_, s, _)) = live.iter().find(|(_, _, shown)| shown.as_deref() == Some(d.as_str())) {
            return Some(s.clone());
        }
    }
    live.sort_by_key(|(t, _, _)| *t);
    live.pop().map(|(_, s, _)| s)
}

/// Whether this session's desktop is Hyprland.
pub fn present() -> bool {
    socket().is_some()
}

/// One request to Hyprland, and its whole answer.
pub async fn ask(request: &str) -> Result<String> {
    let path = socket().context("Hyprland isn't running in this session")?;
    let mut s = tokio::net::UnixStream::connect(&path).await.with_context(|| format!("connect to Hyprland at {}", path.display()))?;
    s.write_all(request.as_bytes()).await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_string(&mut answer)).await.context("Hyprland didn't answer")??;
    Ok(answer)
}

/// A request whose answer is `ok` when it worked.
async fn tell(request: &str) -> Result<()> {
    let answer = ask(request).await?;
    if answer.trim() != "ok" {
        bail!("Hyprland, to `{request}`: {}", answer.trim());
    }
    Ok(())
}

/// One monitor as Hyprland lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub name: String,
    /// Its mode's size in pixels, not turned.
    pub pixels: (i32, i32),
    pub refresh: f64,
    /// Its place in the desktop's units.
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    /// 0 to 7, as Wayland's: odd ones are turned a quarter.
    pub transform: u32,
    pub disabled: bool,
}

impl Monitor {
    /// Its size in the desktop's units, turned as it is.
    pub fn logical(&self) -> (i32, i32) {
        let (w, h) = if self.transform % 2 == 1 { (self.pixels.1, self.pixels.0) } else { self.pixels };
        ((w as f64 / self.scale).round() as i32, (h as f64 / self.scale).round() as i32)
    }

    /// Its size in pixels, turned as it is.
    pub fn turned(&self) -> (i32, i32) {
        if self.transform % 2 == 1 { (self.pixels.1, self.pixels.0) } else { self.pixels }
    }
}

/// The scale Hyprland takes for a monitor of `pixels` when `wanted` is asked: `wanted` if it
/// divides the monitor into whole units, else the nearest that does, searched as Hyprland
/// searches (in 120ths, up before down, up to 89 steps either way); 1 when none does. Asked a
/// scale that doesn't divide, Hyprland picks this one itself but also puts "Invalid scale passed
/// to monitor" on the screen, so the host asks for this one instead.
pub fn clean_scale(pixels: (i32, i32), wanted: f64) -> f64 {
    let (w, h) = (pixels.0 as f64, pixels.1 as f64);
    // Exactly as Hyprland checks it: the logical size, unrounded, is whole.
    let divides = |s: f64| (w / s).round() == w / s && (h / s).round() == h / s;
    let zero = (wanted * 120.0).round();
    let steps = std::iter::once(zero).chain((1..90).flat_map(|i| [zero + i as f64, zero - i as f64]));
    steps.filter(|n| *n > 0.0).map(|n| n / 120.0).find(|s| divides(*s)).unwrap_or(1.0)
}

/// Every monitor, on or off.
pub async fn monitors() -> Result<Vec<Monitor>> {
    let json: serde_json::Value = serde_json::from_str(&ask("j/monitors all").await?).context("Hyprland's monitor list")?;
    Ok(parse_monitors(&json))
}

fn parse_monitors(json: &serde_json::Value) -> Vec<Monitor> {
    json.as_array()
        .into_iter()
        .flatten()
        .map(|m| Monitor {
            name: m["name"].as_str().unwrap_or_default().to_owned(),
            pixels: (m["width"].as_i64().unwrap_or(0) as i32, m["height"].as_i64().unwrap_or(0) as i32),
            refresh: m["refreshRate"].as_f64().unwrap_or(0.0),
            x: m["x"].as_i64().unwrap_or(0) as i32,
            y: m["y"].as_i64().unwrap_or(0) as i32,
            scale: m["scale"].as_f64().unwrap_or(1.0).max(0.1),
            transform: m["transform"].as_u64().unwrap_or(0) as u32,
            disabled: m["disabled"].as_bool().unwrap_or(false),
        })
        .collect()
}

/// A monitor rule: what a monitor is set to.
pub enum Rule {
    On { mode: (i32, i32, f64), at: (i32, i32), scale: f64 },
    Off,
}

/// Set a monitor by a rule, whichever way this Hyprland's config takes one.
pub async fn set(name: &str, rule: &Rule) -> Result<()> {
    let lua = match rule {
        // `disabled = false` too: an earlier rule that turned it off is otherwise kept (0.57.2).
        Rule::On { mode, at, scale } => format!("eval hl.monitor({{ output = {name:?}, disabled = false, mode = \"{}x{}@{}\", position = \"{}x{}\", scale = {scale} }})", mode.0, mode.1, rate(mode.2), at.0, at.1),
        Rule::Off => format!("eval hl.monitor({{ output = {name:?}, disabled = true }})"),
    };
    let answer = ask(&lua).await?;
    if answer.trim() == "ok" {
        return Ok(());
    }
    // A hyprland.conf: the same as a keyword.
    let keyword = match rule {
        Rule::On { mode, at, scale } => format!("keyword monitor {name},{}x{}@{},{}x{},{scale}", mode.0, mode.1, rate(mode.2), at.0, at.1),
        Rule::Off => format!("keyword monitor {name},disable"),
    };
    tell(&keyword).await.with_context(|| format!("(and as Lua: {})", answer.trim()))
}

/// A refresh rate as Hyprland takes it: whole when it is near enough.
fn rate(r: f64) -> String {
    if (r - r.round()).abs() < 0.01 { format!("{}", r.round() as i64) } else { format!("{r:.3}") }
}

/// Make a headless monitor called `name`.
pub async fn create(name: &str) -> Result<()> {
    tell(&format!("output create headless {name}")).await
}

/// Take away a headless monitor.
pub async fn remove(name: &str) -> Result<()> {
    tell(&format!("output remove {name}")).await
}

/// Move the focus (and so new windows) to a monitor.
pub async fn focus(name: &str) -> Result<()> {
    if tell(&format!("eval hl.dispatch(hl.dsp.focus({{ monitor = {name:?} }}))")).await.is_ok() {
        return Ok(());
    }
    tell(&format!("dispatch focusmonitor {name}")).await
}

/// The monitor called `name`, once Hyprland lists it.
pub async fn wait_for(name: &str) -> Result<Monitor> {
    for _ in 0..50 {
        if let Some(m) = monitors().await?.into_iter().find(|m| m.name == name) {
            return Ok(m);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("Hyprland never listed the monitor {name}")
}

/// What the keyboard is set to: XKB's rules, model, layout, variant and options of Hyprland's
/// main keyboard, so typed keys mean what they mean on this computer.
pub async fn keyboard_layout() -> Option<[String; 5]> {
    let json: serde_json::Value = serde_json::from_str(&ask("j/devices").await.ok()?).ok()?;
    let keyboards = json["keyboards"].as_array()?;
    let main = keyboards.iter().find(|k| k["main"].as_bool() == Some(true)).or(keyboards.first())?;
    let field = |k: &str| main[k].as_str().unwrap_or_default().to_owned();
    Some([field("rules"), field("model"), field("layout"), field("variant"), field("options")])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitors_from_hyprland() {
        // Trimmed from `hyprctl -j monitors all` (0.57.2).
        let json = serde_json::json!([
            { "id": 0, "name": "DP-1", "width": 3840, "height": 2160, "refreshRate": 240.016, "x": 0, "y": 0, "scale": 1.25, "transform": 0, "disabled": false },
            { "id": 2, "name": "remoteman-1", "width": 1600, "height": 900, "refreshRate": 120.0, "x": 3072, "y": 0, "scale": 1.0, "transform": 1, "disabled": false },
        ]);
        let list = parse_monitors(&json);
        assert_eq!(list[0].logical(), (3072, 1728));
        assert_eq!(list[1].turned(), (900, 1600));
        assert_eq!(rate(119.95), "119.950");
        assert_eq!(rate(119.997), "120");
        assert_eq!(rate(120.004), "120");
    }

    #[test]
    fn scales_hyprland_takes() {
        // Sizes and scales viewers asked for, and what Hyprland 0.57.2 chose for them itself.
        assert_eq!(clean_scale((2752, 2064), 1.75), 215.0 / 120.0);
        assert_eq!(clean_scale((2862, 1540), 1.25), 1.0);
        assert_eq!(clean_scale((2046, 1450), 1.25), 1.0);
        // Ones that divide are kept.
        assert_eq!(clean_scale((3840, 2160), 1.25), 1.25);
        assert_eq!(clean_scale((1920, 1080), 1.5), 1.5);
        assert_eq!(clean_scale((2560, 1600), 2.0), 2.0);
    }
}
