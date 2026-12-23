//! The host as this program sees it: a user service (`remoteman-host.service`) that it starts
//! and stops through systemd, and the running host's control socket, which says how things
//! stand and takes the owner's changes (crates/remoteman-agent/src/control.rs).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

/// The user service that runs the host. `REMOTEMAN_HOST_UNIT` names another, for tests.
pub fn unit() -> String {
    std::env::var("REMOTEMAN_HOST_UNIT").unwrap_or_else(|_| "remoteman-host.service".into())
}

/// The running host's control socket. `REMOTEMAN_HOST_SOCKET` names another, for tests.
fn socket() -> PathBuf {
    if let Some(path) = std::env::var_os("REMOTEMAN_HOST_SOCKET") {
        return path.into();
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join("remoteman-agent-7791.sock")
}

/// Ask the running host one thing. `None`: no host answers.
pub fn ask(line: &str) -> Option<String> {
    let mut stream = UnixStream::connect(socket()).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    stream.write_all(format!("{line}\n").as_bytes()).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    Some(answer.trim().to_owned())
}

fn systemctl(args: &[&str]) -> Option<String> {
    let out = Command::new("systemctl").arg("--user").args(args).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Whether the host is the system's daemon, with this session's agent attached to it (as the
/// last answer said). The daemon is switched off and on by asking it; the standalone host is
/// a user service that is stopped and started.
static DAEMON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The agent every session runs where the daemon is installed (scripts/install-daemon.sh).
const AGENT_UNIT: &str = "remoteman-agent.service";

/// Whether this computer's host is the daemon, going by what is installed (for when nothing
/// answers to say so).
fn daemon_installed() -> bool {
    std::env::var_os("REMOTEMAN_HOST_UNIT").is_none() && std::path::Path::new("/etc/systemd/user").join(AGENT_UNIT).exists()
}

fn daemon() -> bool {
    DAEMON.load(std::sync::atomic::Ordering::Relaxed)
}

/// On KDE Plasma, let the host control the desktop without KDE asking each time, or take
/// that back. KDE's portal asks on the computer's own screen before a program may take input
/// or make a screen, and nobody may be there to answer; the owner turning sharing on is the
/// answer. The grant is the permission store's `kde-authorized` table, `remote-desktop` row,
/// for the app id the host registers with the portal (crates/remoteman-desktop/src/kde.rs).
fn kde_grant(on: bool) {
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d.eq_ignore_ascii_case("KDE")));
    if !kde {
        return;
    }
    let base = ["--user", "call", "org.freedesktop.impl.portal.PermissionStore", "/org/freedesktop/impl/portal/PermissionStore", "org.freedesktop.impl.portal.PermissionStore"];
    let args: Vec<&str> = if on {
        base.into_iter().chain(["SetPermission", "sbssas", "kde-authorized", "true", "remote-desktop", "dev.remoteman.Host", "1", "yes"]).collect()
    } else {
        base.into_iter().chain(["DeletePermission", "sss", "kde-authorized", "remote-desktop", "dev.remoteman.Host"]).collect()
    };
    let _ = Command::new("busctl").args(args).output();
}

/// Turn sharing on, now and at every sign-in from here on.
pub fn start() {
    kde_grant(true);
    if daemon() {
        let _ = ask("sharing on");
    } else if daemon_installed() {
        // This session's agent isn't running: it is the daemon's to enable, ours to start.
        let _ = systemctl(&["start", AGENT_UNIT]);
    } else {
        let _ = systemctl(&["enable", "--now", &unit()]);
    }
}

/// Restart the user service that shares, if it runs, so that it runs what its AppImage is now
/// (after this AppImage's update). The daemon's agent is the daemon's to update.
pub fn restart_service() {
    if daemon() || daemon_installed() {
        return;
    }
    if systemctl(&["is-active", &unit()]).as_deref() == Some("active") {
        let _ = systemctl(&["restart", &unit()]);
    }
}

/// Turn sharing off, now and at sign-in, until it is turned on again.
pub fn stop() {
    kde_grant(false);
    if daemon() {
        let _ = ask("sharing off");
    } else if !daemon_installed() {
        let _ = systemctl(&["disable", "--now", &unit()]);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub name: String,
    /// When it connected, in seconds since 1970.
    pub since: u64,
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    pub placement: String,
    pub picture: String,
    pub sound: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub fingerprint: String,
    pub name: String,
    pub connected: bool,
}

/// What the device said became of files sent to it: how many it has answered for, and for
/// the last, whether it arrived and where it was put or why not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sent {
    pub answered: u64,
    pub ok: bool,
    pub said: String,
}

/// A new device waiting for its owner's word.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub name: String,
    /// What the device shows too, if it is the one its owner means.
    pub code: String,
}

/// Optional self-hosted WAN relay state reported by `remotemand` / standalone `remoteman-agent`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayInfo {
    pub addr: String,
    pub tls_addr: String,
    pub tls_cert_fp: String,
    pub has_token: bool,
    pub state: String,
    pub observed: Option<String>,
    pub error: Option<String>,
    pub client_path: Option<String>,
    pub restart_needed: bool,
}

impl RelayInfo {
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        v.is_object().then(|| Self {
            addr: v["addr"].as_str().unwrap_or_default().to_owned(),
            tls_addr: v["tls_addr"].as_str().unwrap_or_default().to_owned(),
            tls_cert_fp: v["tls_cert_fp"].as_str().unwrap_or_default().to_owned(),
            has_token: v["has_token"].as_bool().unwrap_or(false),
            state: v["state"].as_str().unwrap_or("off").to_owned(),
            observed: v["observed"].as_str().map(str::to_owned),
            error: v["error"].as_str().map(str::to_owned),
            client_path: v["client_path"].as_str().map(str::to_owned),
            restart_needed: v["restart_needed"].as_bool().unwrap_or(false),
        })
    }

    pub fn path_label(&self) -> Option<&'static str> {
        match self.client_path.as_deref() {
            Some("relayed_udp") => Some("Relayed (UDP)"),
            Some("relayed_tls") => Some("Relayed (TLS)"),
            _ => None,
        }
    }
}

/// How things stand.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// The host runs.
    Sharing { fingerprint: String, port: u16, pairing: bool, clipboard: bool, files: bool, unlock: String, client: Option<Client>, devices: Vec<Device>, sent: Sent, pending: Option<Pending>, graphics: Graphics, relay: RelayInfo },
    /// The host doesn't run because it was stopped (or never started).
    Paused,
    /// The host doesn't run because it failed; why, as far as systemd says.
    Failed(String),
}

/// One GPU reported by the Linux host agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuOption {
    pub id: String,
    pub node: String,
    pub name: String,
    pub discrete: bool,
}

/// Which graphics card encodes, on a computer with two or more.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Graphics {
    /// The computer has two or more cards to choose between.
    pub two: bool,
    /// `auto`, `discrete`, `integrated`, a PCI bus ID, or a render node, as saved: taken when the host next starts.
    pub chosen: String,
    /// What encodes now, in words; empty before the first session.
    pub now: String,
    /// Enumerated GPUs available for selection.
    pub cards: Vec<GpuOption>,
}

/// How the whole-computer host's updates stand, as its daemon says it
/// (crates/remoteman-daemon/src/updater.rs), as every host's window shows it.
pub use remoteman_host_ui::Update;

fn update_from(v: &serde_json::Value) -> Option<Update> {
    let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
    v.is_object().then(|| Update {
        version: text("version"),
        mode: text("mode"),
        said: v["said"].as_bool().unwrap_or(false),
        state: text("state"),
        words: text("words"),
        newer: v["newer"].as_str().map(str::to_owned),
        can_install: v["can_install"].as_bool().unwrap_or(false),
        why_not: text("why_not"),
    })
}

/// The updates as the last answer said them: none from a standalone host, a daemon from before
/// them, or no answer.
static UPDATE: std::sync::Mutex<Option<Update>> = std::sync::Mutex::new(None);

pub fn update() -> Option<Update> {
    UPDATE.lock().unwrap().clone()
}

pub fn state() -> State {
    let status = ask("status").and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    *UPDATE.lock().unwrap() = status.as_ref().and_then(|s| update_from(&s["update"]));
    if let Some(status) = status {
        DAEMON.store(status["daemon"].as_bool().unwrap_or(false), std::sync::atomic::Ordering::Relaxed);
        // The daemon runs on with sharing switched off: to its owner that is "not sharing".
        if status["paused"].as_bool().unwrap_or(false) {
            return State::Paused;
        }
        let text = |v: &serde_json::Value, key: &str| v[key].as_str().unwrap_or_default().to_owned();
        let number = |v: &serde_json::Value, key: &str| v[key].as_u64().unwrap_or(0);
        let client = status["client"].as_object().map(|_| {
            let c = &status["client"];
            Client {
                name: text(c, "name"),
                since: number(c, "since"),
                width: number(c, "width") as u32,
                height: number(c, "height") as u32,
                refresh: number(c, "refresh") as u32,
                placement: text(c, "placement"),
                picture: text(c, "picture"),
                sound: c["sound"].as_bool().unwrap_or(false),
            }
        });
        let devices = status["devices"]
            .as_array()
            .map(|list| list.iter().map(|d| Device { fingerprint: text(d, "fingerprint"), name: text(d, "name"), connected: d["connected"].as_bool().unwrap_or(false) }).collect())
            .unwrap_or_default();
        let port = text(&status, "address").rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(7791);
        return State::Sharing {
            fingerprint: text(&status, "fingerprint"),
            port,
            pairing: status["pairing"].as_bool().unwrap_or(false),
            clipboard: status["clipboard"].as_bool().unwrap_or(false),
            files: status["files"].as_bool().unwrap_or(false),
            // What gets a paired device in while this computer is locked: `off`, `password`, `key`.
            unlock: text(&status, "unlock"),
            client,
            devices,
            pending: status["pending"].as_object().map(|_| Pending { name: text(&status["pending"], "name"), code: text(&status["pending"], "code") }),
            graphics: Graphics {
                two: status["two_cards"].as_bool().unwrap_or(false),
                chosen: text(&status, "graphics"),
                now: text(&status, "encoding_on"),
                cards: status["gpus"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(|g| {
                                let id = text(g, "id");
                                if id.is_empty() {
                                    return None;
                                }
                                Some(GpuOption {
                                    id,
                                    node: text(g, "node"),
                                    name: text(g, "name"),
                                    discrete: g["discrete"].as_bool().unwrap_or(true),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            },
            relay: RelayInfo::from_json(&status["relay"]).unwrap_or_default(),
            sent: Sent { answered: number(&status["sent"], "answered"), ok: status["sent"]["ok"].as_bool().unwrap_or(false), said: text(&status["sent"], "said") },
        };
    }
    match systemctl(&["is-failed", &unit()]).as_deref() {
        Some("failed") => {
            let why = systemctl(&["show", "-p", "Result", "--value", &unit()]).unwrap_or_default();
            State::Failed(if why.is_empty() || why == "success" { "The host stopped unexpectedly".into() } else { format!("The host stopped: {why}") })
        }
        _ => State::Paused,
    }
}

/// This computer's name, and the address a device on the same network reaches it at.
pub fn reach(port: u16) -> (String, String) {
    let name = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_owned()).unwrap_or_else(|_| "localhost".into());
    // The address the system would use to reach another network: nothing is sent.
    let ip = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9").and_then(|_| s.local_addr())).map(|a| a.ip().to_string()).unwrap_or_default();
    let with_port = |host: &str| if port == 7791 { host.to_owned() } else { format!("{host}:{port}") };
    (with_port(&name), if ip.is_empty() { String::new() } else { with_port(&ip) })
}


/// "14 min", "2 h 5 min", "just now".
pub fn ago(since: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let minutes = now.saturating_sub(since) / 60;
    match minutes {
        0 => "just now".into(),
        m if m < 60 => format!("{m} min"),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}
