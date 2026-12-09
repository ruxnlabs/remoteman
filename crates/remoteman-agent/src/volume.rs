//! The graphical user's default PipeWire output, including a virtual speaker selected for
//! streaming. WirePlumber resolves the default afresh if the desktop changes audio devices.
use anyhow::{Context, Result, ensure};
use std::process::Command;

const SINK: &str = "@DEFAULT_AUDIO_SINK@";

fn wpctl(args: &[&str]) -> Result<String> {
    let output = Command::new("wpctl").env("LC_ALL", "C").args(args).output().context("run wpctl")?;
    ensure!(output.status.success(), "wpctl: {}", String::from_utf8_lossy(&output.stderr));
    Ok(String::from_utf8(output.stdout)?)
}

pub fn output_volume(level: Option<u16>, muted: Option<bool>) -> Result<(u16, bool)> {
    if let Some(level) = level {
        wpctl(&["set-volume", SINK, &format!("{}%", level.min(150))])?;
    }
    if let Some(muted) = muted {
        wpctl(&["set-mute", SINK, if muted { "1" } else { "0" }])?;
    }
    let output = wpctl(&["get-volume", SINK])?;
    let mut fields = output.strip_prefix("Volume:").context("missing output volume")?.split_whitespace();
    let scalar: f32 = fields.next().context("missing level")?.parse()?;
    ensure!(scalar.is_finite() && scalar >= 0.0, "invalid output volume");
    Ok(((scalar * 100.0).round() as u16, fields.any(|f| f == "[MUTED]")))
}
