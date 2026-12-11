//! Logging in from a device on a computer whose login manager is greetd, with a Hyprland as
//! its login screen (a greeter such as ReGreet running inside it).
//!
//! It goes as with Plasma Login (plasma.rs): there is one login screen, on the computer's own
//! monitors, run as the greeter's user (`[default_session] user` in /etc/greetd/config.toml,
//! `greeter` unless said) in a logind session of class `greeter`. A device whose owner isn't
//! logged in is handed to an agent on that login screen and sees it mirrored; once its owner
//! has logged in, their session's agent takes the device.
//!
//! What differs: the login screen's Hyprland starts no systemd target (greetd runs it as a
//! plain command), so nothing would start an agent there. The daemon does: while logind has
//! the greeter's session and its Hyprland is up, a transient system unit runs
//! `remoteman-agent --daemon` as the greeter's user, pointed at that Hyprland. (Not a child of
//! the daemon's: the daemon's sandbox hides the GPU.) The unit is stopped when the login screen
//! goes. The agent is believed as on Plasma Login: by its user, which the kernel vouches for,
//! while logind has that user's `greeter` session.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use zbus::zvariant::{OwnedObjectPath, Value};
use zbus::{Connection, Proxy};

use crate::plasma::Plasma;

const SYSTEMD: &str = "org.freedesktop.systemd1";
/// The login screen's agent's unit.
const UNIT: &str = "remoteman-login-screen.service";

/// Whether this computer's login manager is greetd.
pub fn in_use() -> bool {
    std::fs::read_link("/etc/systemd/system/display-manager.service").is_ok_and(|p| p.file_name().is_some_and(|n| n == "greetd.service"))
}

/// The user greetd runs its login screen as.
pub fn greeter_user() -> String {
    std::fs::read_to_string("/etc/greetd/config.toml").ok().and_then(|c| default_session_user(&c)).unwrap_or_else(|| "greeter".into())
}

/// `user` in the `[default_session]` table of greetd's config.
fn default_session_user(config: &str) -> Option<String> {
    let mut inside = false;
    for line in config.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            inside = line == "[default_session]";
            continue;
        }
        if !inside {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "user"
        {
            return Some(value.trim().trim_matches('"').to_owned());
        }
    }
    None
}

/// A Hyprland running as the greeter: its instance and its Wayland socket.
#[derive(Clone, PartialEq, Debug)]
struct Instance {
    signature: String,
    display: String,
}

/// The greeter's live Hyprland, from the lock files under its runtime folder
/// (`hypr/SIGNATURE/hyprland.lock`: the process id, then the Wayland socket's name): the one
/// already served while it lives, else the newest.
fn hyprland_of(runtime: &Path, serving: Option<&Instance>) -> Option<Instance> {
    let mut found: Vec<(std::time::SystemTime, Instance)> = Vec::new();
    for entry in std::fs::read_dir(runtime.join("hypr")).ok()?.flatten() {
        let Ok(lock) = std::fs::read_to_string(entry.path().join("hyprland.lock")) else { continue };
        let mut lines = lock.lines();
        let (Some(pid), Some(display)) = (lines.next().and_then(|p| p.trim().parse::<i32>().ok()), lines.next()) else { continue };
        // SAFETY: signal 0 only asks whether the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !alive || !runtime.join(display.trim()).exists() {
            continue;
        }
        let when = entry.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        found.push((when, Instance { signature: entry.file_name().to_string_lossy().into_owned(), display: display.trim().to_owned() }));
    }
    if let Some(serving) = serving
        && found.iter().any(|(_, i)| i == serving)
    {
        return Some(serving.clone());
    }
    found.into_iter().max_by_key(|(when, _)| *when).map(|(_, i)| i)
}

/// Keep an agent on greetd's login screen while it is up, for as long as the daemon runs.
/// `agent`: the program; `socket`: where the daemon's agents attach.
pub async fn keep_agent(plasma: &Plasma, user: String, agent: PathBuf, socket: PathBuf) {
    let runtime = PathBuf::from(format!("/run/user/{}", plasma.greeter_uid));
    let system = match Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("no agent on greetd's login screen: the system bus: {e:#}");
            return;
        }
    };
    let test = std::env::var_os("REMOTEMAN_TEST_GREETER_UID").is_some();
    let mut running: Option<Instance> = None;
    let mut told_not_hyprland = false;
    // Stale from a daemon before this one: the login screen it served may be gone.
    let _ = stop(&system).await;
    loop {
        let up = test || plasma.login_screen_up().await;
        let instance = if up { hyprland_of(&runtime, running.as_ref()) } else { None };
        if up && instance.is_none() && !told_not_hyprland {
            told_not_hyprland = true;
            tracing::warn!("greetd's login screen is up, but no Hyprland runs as {user}: a device can't be shown this login screen");
        }
        match (&instance, &running) {
            (Some(now), Some(was)) if now == was && active(&system).await => {}
            (Some(now), _) => {
                told_not_hyprland = false;
                match start(&system, &user, &runtime, now, &agent, &socket).await {
                    Ok(()) => {
                        tracing::info!(display = now.display, "an agent runs on greetd's login screen");
                        running = Some(now.clone());
                    }
                    Err(e) => {
                        tracing::warn!("couldn't start an agent on greetd's login screen: {e:#}");
                        running = None;
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
            (None, Some(_)) => {
                if let Err(e) = stop(&system).await {
                    tracing::warn!("couldn't stop the login screen's agent: {e:#}");
                }
                tracing::info!("greetd's login screen has gone, and its agent with it");
                running = None;
            }
            (None, None) => {}
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn manager(system: &Connection) -> Result<Proxy<'static>> {
    Ok(Proxy::new(system, SYSTEMD, "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager").await?)
}

/// Whether the login screen's agent's unit is running (or starting).
async fn active(system: &Connection) -> bool {
    let Ok(manager) = manager(system).await else { return false };
    let Ok(path) = manager.call::<_, _, OwnedObjectPath>("GetUnit", &(UNIT,)).await else { return false };
    let Ok(unit) = Proxy::new(system, SYSTEMD, path, "org.freedesktop.systemd1.Unit").await else { return false };
    let state: String = unit.get_property("ActiveState").await.unwrap_or_default();
    matches!(state.as_str(), "active" | "activating" | "reloading")
}

/// Whether systemd still holds the unit at all (running, stopping or failed).
async fn loaded(system: &Connection) -> bool {
    let Ok(manager) = manager(system).await else { return false };
    let Ok(path) = manager.call::<_, _, OwnedObjectPath>("GetUnit", &(UNIT,)).await else { return false };
    let Ok(unit) = Proxy::new(system, SYSTEMD, path, "org.freedesktop.systemd1.Unit").await else { return false };
    let state: String = unit.get_property("ActiveState").await.unwrap_or_default();
    !matches!(state.as_str(), "inactive" | "")
}

async fn stop(system: &Connection) -> Result<()> {
    if active(system).await {
        manager(system).await?.call::<_, _, OwnedObjectPath>("StopUnit", &(UNIT, "replace")).await.context("stop the unit")?;
        // Gone before its name is used again (a stopping unit's name is still taken).
        for _ in 0..100 {
            if !loaded(system).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    // A failed one is kept until it is reset, and its name would be taken.
    let _ = manager(system).await?.call::<_, _, ()>("ResetFailedUnit", &(UNIT,)).await;
    Ok(())
}

async fn start(system: &Connection, user: &str, runtime: &Path, instance: &Instance, agent: &Path, socket: &Path) -> Result<()> {
    stop(system).await?;
    let mut env = vec![
        format!("XDG_RUNTIME_DIR={}", runtime.display()),
        format!("WAYLAND_DISPLAY={}", instance.display),
        format!("HYPRLAND_INSTANCE_SIGNATURE={}", instance.signature),
        "XDG_SESSION_TYPE=wayland".to_owned(),
        "XDG_CURRENT_DESKTOP=Hyprland".to_owned(),
    ];
    if runtime.join("bus").exists() {
        env.push(format!("DBUS_SESSION_BUS_ADDRESS=unix:path={}", runtime.join("bus").display()));
    }
    if let Ok(level) = std::env::var("RUST_LOG") {
        env.push(format!("RUST_LOG={level}"));
    }
    let program = agent.to_string_lossy().into_owned();
    let argv = vec![program.clone(), "--daemon".to_owned(), "--socket".to_owned(), socket.to_string_lossy().into_owned()];
    let exec: Vec<(String, Vec<String>, bool)> = vec![(program, argv, false)];
    let properties: Vec<(&str, Value)> = vec![
        ("Description", Value::from("remoteman agent: greetd's login screen for paired devices")),
        ("User", Value::from(user)),
        ("Environment", Value::from(env)),
        ("ExecStart", Value::from(exec)),
        ("CollectMode", Value::from("inactive-or-failed")),
    ];
    let aux: Vec<(&str, Vec<(&str, Value)>)> = Vec::new();
    manager(system).await?.call::<_, _, OwnedObjectPath>("StartTransientUnit", &(UNIT, "replace", properties, aux)).await.context("start a unit for it")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_greeter_user_comes_from_default_session() {
        let config = "[terminal]\nvt = 1\n\n[default_session]\ncommand = \"Hyprland --config /etc/greetd/hyprland.lua\"\nuser = \"greeter\"\n";
        assert_eq!(default_session_user(config).as_deref(), Some("greeter"));
        let other = "[default_session]\ncommand = \"x\"\n[initial_session]\nuser = \"nick\"\n";
        assert_eq!(default_session_user(other), None);
        assert_eq!(default_session_user("[default_session]\nuser = 'gdm' # comment\n".replace('\'', "\"").as_str()).as_deref(), Some("gdm"));
    }
}
