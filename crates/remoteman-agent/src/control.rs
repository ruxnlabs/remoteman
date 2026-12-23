//! How the host's owner asks a running host how things stand and changes them: a Unix socket
//! that takes one line and answers. Only the user the host runs as may use it. The host's
//! window and tray icon (`remoteman-tray`) talk to it, and so can a shell:
//!
//!     echo status | socat - UNIX-CONNECT:$XDG_RUNTIME_DIR/remoteman-agent-7791.sock
//!
//! - `status`: one line of JSON: the address, the key's fingerprint, whether pairing is open,
//!   what is allowed, the client being served, and the paired devices.
//! - `pair on|off`: let the next unknown device in (it is remembered, and pairing closes).
//! - `drop`: end the connected device's session; it stays paired.
//! - `revoke FINGERPRINT`: unpair a device (and drop it if it is the one connected).
//! - `allow clipboard|files on|off`: remembered for the next start, and it takes effect at
//!   once: the connected device is told, and what is switched off stops.
//! - `allow graphics auto|discrete|integrated|PCI_BUS|RENDER_NODE`: which card encodes
//!   (`gpu.rs`); remembered, and taken from the host's next start.
//! - `allow input-backend auto|uhid|uhid-full|eis`: Linux input backend preference;
//!   remembered for the next start and reflected in `status` under `input`.
//! - `update [check | install [anyway]]`, `set updates off|check|install`: the whole-computer
//!   host's updates, asked of its daemon (`status` has how they stand, under `update`).

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::sync::atomic::Ordering;

use remoteman_core::Message;
use remoteman_core::host::Host;
use remoteman_uhid::InputBackendMode;

use crate::session::Allowed;

/// The socket of the host listening on `port`, in this user's runtime folder. The port is in
/// the name so that a second host (a test's, on another port) never takes the first one's.
pub fn default_path(port: u16) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("remoteman-agent-{port}.sock"))
}

/// What the owner switched on, kept across restarts in the state folder.
#[derive(Default)]
pub struct Saved {
    pub files: bool,
    pub clipboard: bool,
    /// What gets a paired device into this computer while it is locked (`session::UNLOCK_*`).
    pub unlock: u8,
    /// The card to encode on: `auto`, `discrete`, `integrated`, a PCI bus ID, or a render node.
    pub graphics: String,
    /// Requested Linux input backend mode (`auto`, `uhid`, `uhid-full`, `eis`).
    pub input_backend: InputBackendMode,
    /// Optional self-hosted WAN relay configuration (standalone mode).
    pub relay: remoteman_core::RelayConfig,
}

impl Saved {
    pub fn load(state: &Path) -> Self {
        let text = std::fs::read_to_string(state.join("host-settings")).unwrap_or_default();
        let on = |key: &str| text.lines().any(|l| l.trim() == format!("{key}=on"));
        let val = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(&format!("{key}="))).map(str::to_owned).filter(|s| !s.is_empty());
        let unlock = match text.lines().find_map(|l| l.trim().strip_prefix("unlock=")) {
            Some("password") => crate::session::UNLOCK_WITH_PASSWORD,
            Some("key") => crate::session::UNLOCK_WITH_KEY,
            _ => crate::session::UNLOCK_OFF,
        };
        let graphics = val("graphics").unwrap_or_else(|| "auto".into());
        let input_backend = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("input_backend="))
            .and_then(InputBackendMode::parse)
            .unwrap_or(InputBackendMode::Auto);
        let relay = remoteman_core::RelayConfig {
            addr: val("relay_addr").unwrap_or_default(),
            tls_addr: val("relay_tls"),
            tls_cert_fp: val("relay_tls_fp"),
            token: val("relay_token"),
        }
        .normalized();
        Self { files: on("files"), clipboard: on("clipboard"), unlock, graphics, input_backend, relay }
    }

    pub fn save(&self, state: &Path) -> std::io::Result<()> {
        let word = |on: bool| if on { "on" } else { "off" };
        let r = self.relay.clone().normalized();
        std::fs::create_dir_all(state)?;
        let graphics = if self.graphics.trim().is_empty() { "auto" } else { self.graphics.trim() };
        let mut out = format!(
            "files={}\nclipboard={}\nunlock={}\ngraphics={}\ninput_backend={}\n",
            word(self.files),
            word(self.clipboard),
            unlock_word(self.unlock),
            graphics,
            self.input_backend,
        );
        if !r.addr.is_empty() {
            out.push_str(&format!("relay_addr={}\n", r.addr));
        }
        if let Some(v) = r.tls_addr {
            out.push_str(&format!("relay_tls={v}\n"));
        }
        if let Some(v) = r.tls_cert_fp {
            out.push_str(&format!("relay_tls_fp={v}\n"));
        }
        if let Some(v) = r.token {
            out.push_str(&format!("relay_token={v}\n"));
        }
        std::fs::write(state.join("host-settings"), out)
    }
}

/// Resolve the effective Linux input backend mode using precedence:
/// CLI `--input-backend` > `RM_INPUT_BACKEND` env var > persisted `host-settings` > `Auto`.
pub fn resolve_input_backend(
    cli: Option<InputBackendMode>,
    env: Option<&str>,
    saved: Option<InputBackendMode>,
) -> InputBackendMode {
    if let Some(mode) = cli {
        return mode;
    }
    if let Some(raw) = env.map(str::trim).filter(|s| !s.is_empty()) {
        match InputBackendMode::parse(raw) {
            Some(mode) => return mode,
            None => tracing::warn!(
                value = raw,
                "invalid RM_INPUT_BACKEND value; expected auto|uhid|uhid-full|eis, falling back"
            ),
        }
    }
    saved.unwrap_or(InputBackendMode::Auto)
}

/// The setting for a locked computer, as it is written and said.
fn unlock_word(unlock: u8) -> &'static str {
    match unlock {
        crate::session::UNLOCK_WITH_PASSWORD => "password",
        crate::session::UNLOCK_WITH_KEY => "key",
        _ => "off",
    }
}

/// What the host offers, given what is allowed now.
pub fn features(allowed: &Allowed) -> Vec<String> {
    let mut features: Vec<String> = [
        "video",
        "input",
        "cursor",
        "placement",
        "mirror",
        "displays",
        "configure",
        "sound",
        "output_volume",
        "mic",
        "camera",
        remoteman_core::host::BUTTON_AT,
        remoteman_core::host::RELATIVE_START,
    ]
    .map(String::from)
    .to_vec();
    if crate::gamepad::available() {
        features.push("gamepad".into());
    }
    if allowed.files.load(Ordering::Relaxed) {
        features.push("files".into());
    }
    if allowed.clipboard.load(Ordering::Relaxed) {
        features.push("clipboard".into());
    }
    features
}

/// Start answering at `path`. If something already answers there (another host of this user's
/// on the same port can't exist, but a stale name might be someone's), it is left alone and
/// this host runs without a control socket.
/// What listens for devices behind this control socket.
pub enum Behind {
    /// This program itself (the standalone host).
    Own(Weak<Host>),
    /// The system's daemon, at this socket: this program is the agent of one desktop
    /// session, and what belongs to the daemon (who is paired, pairing, the address) is
    /// asked of it.
    Daemon(PathBuf),
}

/// The same, for the length of one request.
enum Back<'a> {
    Own(std::sync::Arc<Host>),
    Daemon(&'a Path),
}

/// One request to the daemon (as `remotemand ctl` makes them), and its answer.
fn ask_daemon(socket: &Path, line: &str) -> Option<String> {
    use std::io::Read;
    let mut stream = UnixStream::connect(socket).ok()?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
    remoteman_core::relay::ToDaemon::Control(line.to_owned()).write(&mut stream).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    Some(answer)
}

impl Back<'_> {
    /// Ask the daemon and say `ok` if its answer begins with one of these.
    fn daemon(socket: &Path, line: &str, good: &[&str]) -> String {
        match ask_daemon(socket, line) {
            Some(said) if good.iter().any(|g| said.starts_with(g)) => "ok\n".into(),
            Some(said) => said,
            None => "the daemon isn't answering\n".into(),
        }
    }

    fn link(&self, allowed: &Allowed) -> Option<remoteman_core::host::Link> {
        match self {
            Back::Own(host) => host.link(),
            Back::Daemon(_) => allowed.link.lock().unwrap().clone(),
        }
    }
}

pub fn serve(path: &Path, behind: Behind, allowed: Allowed, state: PathBuf) {
    if UnixStream::connect(path).is_ok() {
        return tracing::warn!("{} is in use: this host can't be asked how it stands", path.display());
    }
    // Nobody answers: a name left behind by a host that was killed.
    let _ = std::fs::remove_file(path);
    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) => return tracing::warn!("no control socket at {}: {e}", path.display()),
    };
    let _ = std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    let _ = std::thread::Builder::new().name("control".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            // SAFETY: a plain struct filled in by the kernel, with its size passed along.
            let peer_uid = unsafe {
                let mut cred: libc::ucred = std::mem::zeroed();
                let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
                let rc = libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len);
                (rc == 0 && len as usize == std::mem::size_of::<libc::ucred>()).then_some(cred.uid)
            };
            // SAFETY: no arguments, no state.
            if peer_uid != Some(unsafe { libc::geteuid() }) {
                continue;
            }
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
            let mut line = String::new();
            if BufReader::new(std::io::Read::take(&stream, 4096)).read_line(&mut line).is_err() && line.is_empty() {
                continue;
            }
            let line = line.lines().next().unwrap_or("");
            let answer = match &behind {
                Behind::Own(host) => match host.upgrade() {
                    Some(host) => answer(&Back::Own(host), &allowed, &state, line.trim()),
                    None => "the host is stopping\n".into(),
                },
                Behind::Daemon(socket) => answer(&Back::Daemon(socket), &allowed, &state, line.trim()),
            };
            let _ = (&stream).write_all(answer.as_bytes());
        }
    });
}

/// Send a file to the connected device, on a thread of its own. The device decides where it
/// goes and answers when it has it (`Allowed::sent`).
fn send_file(link: Option<remoteman_core::host::Link>, path: &Path) -> Result<(), String> {
    use std::io::Read;
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let link = link.ok_or("no device is connected")?;
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let header = remoteman_core::media::FileHeader { id: NEXT.fetch_add(1, Ordering::Relaxed), name, size };
    let blob = link.open_blob(remoteman_core::media::BLOB_FILE, serde_json::to_string(&header).unwrap_or_default());
    std::thread::Builder::new()
        .name("file".into())
        .spawn(move || {
            let mut piece = vec![0u8; 256 * 1024];
            loop {
                match file.read(&mut piece) {
                    Ok(0) => {
                        let _ = blob.finish();
                        return;
                    }
                    Ok(n) if blob.write(&piece[..n]) => {}
                    // The connection went, or the file can't be read on: given up (dropping
                    // the blob tells the device).
                    _ => return,
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn populate_agent_status(status: &mut serde_json::Value, allowed: &Allowed, state: &Path) {
    let sent = {
        let sent = allowed.sent.lock().unwrap();
        serde_json::json!({ "answered": sent.0, "ok": sent.1, "said": sent.2 })
    };
    status["clipboard"] = allowed.clipboard.load(Ordering::Relaxed).into();
    status["files"] = allowed.files.load(Ordering::Relaxed).into();
    status["unlock"] = unlock_word(allowed.unlock.load(Ordering::Relaxed)).into();
    // Which card encodes: as saved (for the next start), and as chosen at this one.
    let saved_gpu = Saved::load(state).graphics;
    let cards = crate::gpu::available_cards();
    status["graphics"] = saved_gpu.into();
    status["two_cards"] = (crate::gpu::two_cards() || cards.len() > 1).into();
    status["encoding_on"] = crate::gpu::encoding_on().into();
    status["gpus"] = cards
        .iter()
        .map(|c| {
            serde_json::json!({
                "id": c.bus,
                "node": c.node.to_string_lossy(),
                "name": c.name,
                "discrete": c.discrete,
            })
        })
        .collect::<Vec<_>>()
        .into();
    status["input"] = allowed.input_status.to_json();
    status["client"] = serde_json::to_value(&*allowed.now.lock().unwrap()).unwrap_or_default();
    status["sent"] = sent;
}

fn answer(back: &Back, allowed: &Allowed, state: &Path, line: &str) -> String {
    if let Some(rest) = line.trim().strip_prefix("set relay ") {
        return match back {
            Back::Daemon(socket) => ask_daemon(socket, line.trim()).unwrap_or_else(|| "the daemon isn't answering\n".into()),
            Back::Own(_) => match serde_json::from_str::<remoteman_core::RelayConfig>(rest.trim()) {
                Ok(cfg) => {
                    let saved = Saved { relay: cfg.normalized(), ..Saved::load(state) };
                    match saved.save(state) {
                        Ok(()) => "ok\n".into(),
                        Err(e) => format!("couldn't save relay settings: {e}\n"),
                    }
                }
                Err(e) => format!("invalid relay JSON: {e}\n"),
            },
        };
    }
    if line.trim() == "clear relay" {
        return match back {
            Back::Daemon(socket) => ask_daemon(socket, "clear relay").unwrap_or_else(|| "the daemon isn't answering\n".into()),
            Back::Own(_) => {
                let saved = Saved { relay: remoteman_core::RelayConfig::default(), ..Saved::load(state) };
                match saved.save(state) {
                    Ok(()) => "ok\n".into(),
                    Err(e) => format!("couldn't clear relay settings: {e}\n"),
                }
            }
        };
    }
    // A path may have spaces in it: everything after the word.
    if let Some(path) = line.trim().strip_prefix("send ") {
        if !allowed.files.load(Ordering::Relaxed) {
            return "files are switched off on this computer\n".into();
        }
        return match send_file(back.link(allowed), Path::new(path.trim())) {
            Ok(()) => "ok\n".into(),
            Err(why) => format!("{why}\n"),
        };
    }
    let mut words = line.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("status") | None, _, _) => {
            // What is the listening side's: this program's own, or asked of the daemon.
            let mut status = match back {
                Back::Own(host) => {
                    let rs = host.relay_status();
                    let saved = Saved::load(state).relay;
                    serde_json::json!({
                        "address": host.address.to_string(),
                        "fingerprint": host.fingerprint,
                        "pairing": host.pairing(),
                        "pending": host.pending(),
                        "devices": host.devices(),
                        "daemon": false,
                        "paused": false,
                        "relay": {
                            "addr": saved.addr,
                            "tls_addr": saved.tls_addr.unwrap_or_default(),
                            "tls_cert_fp": saved.tls_cert_fp.unwrap_or_default(),
                            "has_token": saved.token.is_some(),
                            "state": rs.state,
                            "observed": rs.observed,
                            "error": rs.error,
                            "client_path": host.client_connection_path().as_str(),
                            "restart_needed": false,
                        },
                    })
                },
                Back::Daemon(socket) => match ask_daemon(socket, "owner").and_then(|said| serde_json::from_str::<serde_json::Value>(said.trim()).ok()).filter(|v| v.is_object()) {
                    Some(mut of_daemon) => {
                        of_daemon["daemon"] = true.into();
                        of_daemon
                    }
                    None => return "the daemon isn't answering\n".into(),
                },
            };
            populate_agent_status(&mut status, allowed, state);
            format!("{status}\n")
        }
        // Pairing opened here waits for its owner's word on the device that comes (the
        // code is in `status`); `--pair` on the command line trusts the first to come.
        (Some("pair"), Some(word @ ("on" | "off")), _) => match back {
            Back::Own(host) => {
                host.set_confirm(true);
                host.set_pairing(word == "on");
                if word == "off" {
                    host.decide(false);
                }
                "ok\n".into()
            }
            Back::Daemon(socket) => Back::daemon(socket, if word == "on" { "pair ask" } else { "pair off" }, &["ok", "pairing is"]),
        },
        (Some("pair"), Some(word @ ("accept" | "decline")), _) => match back {
            Back::Own(host) => if host.decide(word == "accept") { "ok\n".into() } else { "no device is waiting\n".into() },
            Back::Daemon(socket) => Back::daemon(socket, &format!("pair {word}"), &["ok"]),
        },
        (Some("drop"), _, _) => match back {
            Back::Own(host) => if host.drop_client() { "ok\n".into() } else { "no device is connected\n".into() },
            Back::Daemon(socket) => Back::daemon(socket, "drop", &["the client was dropped"]),
        },
        (Some("revoke"), Some(fingerprint), _) => match back {
            Back::Own(host) => match host.revoke(fingerprint) {
                Ok(true) => "ok\n".into(),
                Ok(false) => "no such device\n".into(),
                Err(e) => format!("the list couldn't be saved: {e:#}\n"),
            },
            Back::Daemon(socket) => match ask_daemon(socket, &format!("revoke {fingerprint}")) {
                Some(said) if said.contains("is no longer trusted") => "ok\n".into(),
                Some(said) => said,
                None => "the daemon isn't answering\n".into(),
            },
        },
        // With the daemon, sharing is switched off and on there (it turns every device away
        // meanwhile and keeps running); the standalone host is its own service to stop.
        (Some("sharing"), Some(word @ ("on" | "off")), _) => match back {
            Back::Own(_) => "this host is switched off by stopping it\n".into(),
            Back::Daemon(socket) => Back::daemon(socket, &format!("sharing {word}"), &["ok"]),
        },
        // What gets a paired device in while this computer is locked.
        (Some("allow"), Some("unlock"), Some(word @ ("off" | "password" | "key"))) => {
            let unlock = match word {
                "password" => crate::session::UNLOCK_WITH_PASSWORD,
                "key" => crate::session::UNLOCK_WITH_KEY,
                _ => crate::session::UNLOCK_OFF,
            };
            allowed.unlock.store(unlock, Ordering::Relaxed);
            let saved = Saved { files: allowed.files.load(Ordering::Relaxed), clipboard: allowed.clipboard.load(Ordering::Relaxed), unlock, ..Saved::load(state) };
            match saved.save(state) {
                Ok(()) => "ok\n".into(),
                Err(e) => format!("done, but it won't be remembered: {e}\n"),
            }
        }
        // Which card encodes, from the host's next start.
        (Some("allow"), Some("graphics"), Some(word)) => {
            let cards = crate::gpu::available_cards();
            match validate_graphics_choice(word, &cards) {
                Ok(choice) => {
                    let saved = Saved { graphics: choice, ..Saved::load(state) };
                    match saved.save(state) {
                        Ok(()) => "ok\n".into(),
                        Err(e) => format!("it couldn't be remembered: {e}\n"),
                    }
                }
                Err(msg) => format!("{msg}\n"),
            }
        }
        // Which Linux input backend to use (`auto`, `uhid`, `uhid-full`, `eis`).
        (Some("allow"), Some("input-backend"), Some(word)) => {
            let Some(mode) = InputBackendMode::parse(word) else {
                return "allow input-backend auto|uhid|uhid-full|eis\n".into();
            };
            allowed.set_input_backend_mode(mode);
            allowed.input_status.set_requested(mode);
            let saved = Saved { input_backend: mode, ..Saved::load(state) };
            match saved.save(state) {
                Ok(()) => "ok\n".into(),
                Err(e) => format!("done, but it won't be remembered: {e}\n"),
            }
        }
        (Some("allow"), Some(what @ ("clipboard" | "files")), Some(word @ ("on" | "off"))) => {
            let on = word == "on";
            if what == "clipboard" { &allowed.clipboard } else { &allowed.files }.store(on, Ordering::Relaxed);
            let saved = Saved { files: allowed.files.load(Ordering::Relaxed), clipboard: allowed.clipboard.load(Ordering::Relaxed), unlock: allowed.unlock.load(Ordering::Relaxed), ..Saved::load(state) };
            let kept = saved.save(state);
            // The next client hears it in the hello; the connected one is told now. A
            // clipboard being shared stops as if the client had switched it off; a file
            // opened after this is refused where files are taken.
            match back {
                Back::Own(host) => {
                    host.set_features(features(allowed));
                    if what == "clipboard" && !on {
                        host.tell_handler(Message::Clipboard { on: false });
                    }
                }
                // (The daemon's hello lists everything an agent might allow; the connected
                // device is told what this session allows now. A clipboard being shared
                // stops by itself: the session sees the switch, session.rs,
                // `clipboard_switched_off`.)
                Back::Daemon(_) => {
                    if let Some(link) = back.link(allowed) {
                        link.send_message(Message::Features { features: features(allowed) });
                    }
                }
            }
            match kept {
                Ok(()) => "ok\n".into(),
                Err(e) => format!("done, but it won't be remembered: {e}\n"),
            }
        }
        // The whole-computer host's updates are the daemon's (crates/remoteman-daemon/src/
        // updater.rs); it says what the asker may do. The standalone host has none: a newer
        // AppImage replaces it.
        (Some("update"), _, _) | (Some("set"), Some("updates"), _) => match back {
            Back::Own(_) => "this host doesn't update itself: a newer AppImage from https://remoteman.ruxn.com/ replaces it\n".into(),
            Back::Daemon(socket) => ask_daemon(socket, line).unwrap_or_else(|| "the daemon isn't answering\n".into()),
        },
        _ => "status | sharing on|off | pair on|off|accept|decline | drop | revoke FINGERPRINT | allow clipboard|files on|off | allow unlock off|password|key | allow graphics discrete|integrated | allow input-backend auto|uhid|uhid-full|eis | send PATH | update [check | install [anyway]] | set updates off|check|install\n".into(),
    }
}

fn looks_like_pci_bus(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 12
        && b[4] == b':'
        && b[7] == b':'
        && b[10] == b'.'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11].iter().all(|&i| b[i].is_ascii_hexdigit())
}

fn looks_like_render_node(s: &str) -> bool {
    s.strip_prefix("/dev/dri/renderD")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn validate_graphics_choice(word: &str, cards: &[remoteman_gpu::cards::Card]) -> Result<String, String> {
    let w = word.trim();
    match w {
        "auto" | "discrete" | "integrated" => return Ok(w.to_owned()),
        _ => {}
    }
    if let Some(card) = remoteman_gpu::cards::card_by_selector(w, cards) {
        return Ok(card.bus.clone());
    }
    if cards.is_empty() && (looks_like_pci_bus(w) || looks_like_render_node(w)) {
        return Ok(w.to_owned());
    }
    Err("allow graphics auto|discrete|integrated|PCI_BUS|RENDER_NODE".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoteman_uhid::RouteState;

    struct TempState(PathBuf);

    impl TempState {
        fn new(label: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "remoteman-agent-control-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempState {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn saved_input_backend_roundtrip_and_legacy_file_compat() {
        let dir = TempState::new("saved");

        // Legacy host-settings file without input_backend= defaults to Auto while keeping
        // existing keys intact.
        std::fs::write(
            dir.0.join("host-settings"),
            "files=on\nclipboard=off\nunlock=password\ngraphics=integrated\n",
        )
        .unwrap();
        let legacy = Saved::load(&dir.0);
        assert!(legacy.files);
        assert!(!legacy.clipboard);
        assert_eq!(legacy.unlock, crate::session::UNLOCK_WITH_PASSWORD);
        assert_eq!(legacy.graphics, "integrated");
        assert_eq!(legacy.input_backend, InputBackendMode::Auto);

        // Unknown input_backend value falls back to Auto.
        std::fs::write(
            dir.0.join("host-settings"),
            "files=off\nclipboard=on\nunlock=key\ngraphics=discrete\ninput_backend=bogus\n",
        )
        .unwrap();
        let unknown = Saved::load(&dir.0);
        assert!(!unknown.files);
        assert!(unknown.clipboard);
        assert_eq!(unknown.unlock, crate::session::UNLOCK_WITH_KEY);
        assert_eq!(unknown.graphics, "discrete");
        assert_eq!(unknown.input_backend, InputBackendMode::Auto);

        // Save + load roundtrips every InputBackendMode alongside the other settings.
        for mode in [
            InputBackendMode::Auto,
            InputBackendMode::Uhid,
            InputBackendMode::UhidFull,
            InputBackendMode::Eis,
        ] {
            let to_save = Saved {
                files: true,
                clipboard: true,
                unlock: crate::session::UNLOCK_WITH_KEY,
                graphics: "integrated",
                input_backend: mode,
            };
            to_save.save(&dir.0).unwrap();
            let raw = std::fs::read_to_string(dir.0.join("host-settings")).unwrap();
            assert!(
                raw.lines().any(|l| l == format!("input_backend={mode}")),
                "missing input_backend={mode} in:\n{raw}"
            );
            let loaded = Saved::load(&dir.0);
            assert!(loaded.files);
            assert!(loaded.clipboard);
            assert_eq!(loaded.unlock, crate::session::UNLOCK_WITH_KEY);
            assert_eq!(loaded.graphics, "integrated");
            assert_eq!(loaded.input_backend, mode);
        }
    }

    #[test]
    fn resolve_input_backend_precedence() {
        // 1. CLI beats env and saved.
        assert_eq!(
            resolve_input_backend(
                Some(InputBackendMode::Eis),
                Some("uhid"),
                Some(InputBackendMode::UhidFull),
            ),
            InputBackendMode::Eis
        );
        assert_eq!(
            resolve_input_backend(
                Some(InputBackendMode::Auto),
                Some("invalid"),
                Some(InputBackendMode::Eis),
            ),
            InputBackendMode::Auto
        );

        // 2. Valid env beats saved.
        assert_eq!(
            resolve_input_backend(None, Some("uhid-full"), Some(InputBackendMode::Eis)),
            InputBackendMode::UhidFull
        );
        assert_eq!(
            resolve_input_backend(None, Some("  UHID "), Some(InputBackendMode::Eis)),
            InputBackendMode::Uhid
        );

        // Invalid or empty env falls back to saved, then Auto.
        assert_eq!(
            resolve_input_backend(None, Some("bogus"), Some(InputBackendMode::Uhid)),
            InputBackendMode::Uhid
        );
        assert_eq!(
            resolve_input_backend(None, Some("   "), Some(InputBackendMode::Eis)),
            InputBackendMode::Eis
        );
        assert_eq!(
            resolve_input_backend(None, Some("bogus"), None),
            InputBackendMode::Auto
        );

        // 3. Saved beats default.
        assert_eq!(
            resolve_input_backend(None, None, Some(InputBackendMode::UhidFull)),
            InputBackendMode::UhidFull
        );

        // 4. Default is Auto.
        assert_eq!(
            resolve_input_backend(None, None, None),
            InputBackendMode::Auto
        );
    }

    #[test]
    fn status_input_block_schema_and_allow_command() {
        let dir = TempState::new("status");
        let allowed = Allowed::default();
        assert_eq!(allowed.input_backend_mode(), InputBackendMode::Auto);

        let mut status = serde_json::json!({ "daemon": false });
        populate_agent_status(&mut status, &allowed, &dir.0);

        let input = status["input"].as_object().expect("status.input must be an object");
        let expected_keys = [
            "requested",
            "active",
            "state",
            "reason",
            "uhid_mouse",
            "uhid_relative",
            "uhid_keyboard",
            "uhid_abs",
            "fallback_routed",
            "wheel_hi_res_multiplier",
        ];
        assert_eq!(input.len(), expected_keys.len());
        for key in expected_keys {
            assert!(input.contains_key(key), "missing status.input key {key}");
        }
        assert_eq!(status["input"]["requested"], "auto");
        assert!(status["input"]["active"].is_null());
        assert_eq!(status["input"]["state"], "idle");
        assert!(status["input"]["reason"].is_null());
        assert_eq!(status["input"]["uhid_mouse"], 0);
        assert_eq!(status["input"]["uhid_relative"], 0);
        assert_eq!(status["input"]["uhid_keyboard"], 0);
        assert_eq!(status["input"]["uhid_abs"], 0);
        assert_eq!(status["input"]["fallback_routed"], 0);
        assert_eq!(status["input"]["wheel_hi_res_multiplier"], 1);

        // `allow input-backend` updates Allowed, StatusTracker, and persisted Saved.
        let dummy_sock = dir.0.join("unused.sock");
        let back = Back::Daemon(&dummy_sock);
        assert_eq!(
            answer(&back, &allowed, &dir.0, "allow input-backend uhid-full"),
            "ok\n"
        );
        assert_eq!(allowed.input_backend_mode(), InputBackendMode::UhidFull);
        assert_eq!(Saved::load(&dir.0).input_backend, InputBackendMode::UhidFull);

        // Live telemetry updates surface through status["input"].
        allowed.input_status.set_route(Some("uhid-full"), RouteState::Active, None);
        allowed.input_status.set_multiplier(120);
        allowed.input_status.inc_mouse();
        allowed.input_status.inc_relative();
        allowed.input_status.inc_keyboard();
        allowed.input_status.inc_abs();
        allowed.input_status.inc_fallback();

        let mut updated = serde_json::json!({ "daemon": false });
        populate_agent_status(&mut updated, &allowed, &dir.0);
        assert_eq!(updated["input"]["requested"], "uhid-full");
        assert_eq!(updated["input"]["active"], "uhid-full");
        assert_eq!(updated["input"]["state"], "active");
        assert!(updated["input"]["reason"].is_null());
        assert_eq!(updated["input"]["uhid_mouse"], 1);
        assert_eq!(updated["input"]["uhid_relative"], 1);
        assert_eq!(updated["input"]["uhid_keyboard"], 1);
        assert_eq!(updated["input"]["uhid_abs"], 1);
        assert_eq!(updated["input"]["fallback_routed"], 1);
        assert_eq!(updated["input"]["wheel_hi_res_multiplier"], 120);

        // Invalid value is rejected without overwriting existing state.
        let rejected = answer(&back, &allowed, &dir.0, "allow input-backend invalid");
        assert_ne!(rejected, "ok\n");
        assert_eq!(allowed.input_backend_mode(), InputBackendMode::UhidFull);
        assert_eq!(Saved::load(&dir.0).input_backend, InputBackendMode::UhidFull);

        // Other `allow` updates preserve persisted input_backend.
        assert_eq!(answer(&back, &allowed, &dir.0, "allow graphics integrated"), "ok\n");
        assert_eq!(answer(&back, &allowed, &dir.0, "allow unlock key"), "ok\n");
        let after = Saved::load(&dir.0);
        assert!(status["gpus"].is_array());
        assert_eq!(after.graphics, "integrated");
        assert_eq!(after.unlock, crate::session::UNLOCK_WITH_KEY);
        assert_eq!(after.input_backend, InputBackendMode::UhidFull);

        assert_eq!(answer(&back, &allowed, &dir.0, "allow graphics auto"), "ok\n");
        assert_eq!(Saved::load(&dir.0).graphics, "auto");

        let mock_cards = [
            remoteman_gpu::cards::Card {
                node: PathBuf::from("/dev/dri/renderD128"),
                vendor: Some(0x10de),
                bus: "0000:01:00.0".into(),
                name: "RTX 4090".into(),
                discrete: true,
            },
            remoteman_gpu::cards::Card {
                node: PathBuf::from("/dev/dri/renderD129"),
                vendor: Some(0x10de),
                bus: "0000:0b:00.0".into(),
                name: "RTX 4070".into(),
                discrete: true,
            },
        ];
        assert_eq!(validate_graphics_choice("auto", &mock_cards).unwrap(), "auto");
        assert_eq!(validate_graphics_choice("discrete", &mock_cards).unwrap(), "discrete");
        assert_eq!(validate_graphics_choice("integrated", &mock_cards).unwrap(), "integrated");
        assert_eq!(validate_graphics_choice("0000:0b:00.0", &mock_cards).unwrap(), "0000:0b:00.0");
        assert_eq!(validate_graphics_choice("/dev/dri/renderD128", &mock_cards).unwrap(), "0000:01:00.0");
        assert!(validate_graphics_choice("0000:99:00.0", &mock_cards).is_err());
        assert!(validate_graphics_choice("bogus", &mock_cards).is_err());
    }
}
