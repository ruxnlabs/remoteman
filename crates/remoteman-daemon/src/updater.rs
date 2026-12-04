//! Updates of the whole-computer host, as the Windows host updates itself
//! (crates/remoteman-host-windows/src/updater.rs). It looks for a newer release by itself, a
//! minute after it starts and every 12 hours after that, and when asked (`ctl update check`,
//! Remoteman Host's Check Now). What it finds goes to the log and into `owner` (`update`), where
//! Remoteman Host shows it with an Install button; `ctl update install` downloads it and
//! installs it. With `ctl set updates install` (Remoteman Host's switch, off unless the owner
//! turns it on) or `--updates install` it installs by itself, once no device is connected.
//! Never while one is: Remoteman Host asks the owner first, and then says `update install
//! anyway`, which lets the device go.
//!
//! Where from: remoteman's own downloads. The newest `remoteman-host-X.Y.Z-x86_64.AppImage` that
//! https://remoteman.ruxn.com/ links (`update::newest_on_page`), from https://files.ruxn.com/,
//! with the `.sha256` published beside it, fetched with the system's curl over HTTPS only, on
//! redirects too. Trust rests on TLS to RUXN's two domains and on the file matching that SHA-256,
//! and, once remoteman's releases are signed (`update::RELEASE_KEY`), on the signature published
//! beside the SHA-256 (`NAME.sha256.sig`, made by scripts/sign-release.sh): with the key set, a
//! release without a good one isn't installed. The AppImage is kept in `/var/lib/remoteman/
//! updates`, which only root can read, and older ones are deleted.
//!
//! How: only the daemon of the whole-computer install can install one (`installable`): root,
//! started by systemd from `/usr/local/lib/remoteman`, with the options scripts/install-daemon.sh
//! writes and nothing else (`--user NAME --login screen|key`; `--updates` is kept in the state
//! folder instead). The update is that install run again from the new AppImage, as Remoteman
//! Host's "Update the Whole-Computer Host…" runs it: `<AppImage> install <screen|key>`, for the
//! same user, unpacked in `updates/unpacked` (no FUSE needed). It restarts this daemon, so it
//! runs as a unit of its own (`systemd-run`, `remoteman-update.service`), with its output in
//! `updates/update.log`. The install also puts
//! the AppImage beside the programs (`remoteman-host.AppImage`), which Remoteman Host runs from
//! when it is newer than itself: the app is updated with the service. `updates/pending.json`
//! says which version was being installed, so that the daemon that starts next says how it went.
//!
//! `--updates off`, or `{"mode":"off"}` in `updates.json` (which `ctl set updates off` writes),
//! has the daemon never look by itself. A daemon that isn't the whole-computer install's (one run
//! by hand, say) doesn't look by itself unless `--updates` says so, and never installs.
//!
//! For tests, `REMOTEMAN_UPDATE_PAGE`, `REMOTEMAN_UPDATE_FILES` and `REMOTEMAN_UPDATE_KEY` put
//! another download page, folder and release key in place of remoteman's (plain HTTP only to
//! this computer itself). They are read from the daemon's environment, which only root sets.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use remoteman_core::host::Host;
use remoteman_core::update::{self, LINUX_HOST, Mode, Release, State, Version};

/// The first look, after the daemon has started (and the network is likely up).
const FIRST: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(12 * 3600);
/// After a look that failed.
const AGAIN: Duration = Duration::from_secs(3600);
/// How often an update that installs by itself looks whether the device has gone.
const DEVICE_WAIT: Duration = Duration::from_secs(60);
/// How often a daemon whose update runs looks whether it has ended (it is only still there to
/// look if the install failed before restarting it).
const INSTALL_WAIT: Duration = Duration::from_secs(30);
/// The longest an install may take.
const INSTALL_LIMIT: Duration = Duration::from_secs(20 * 60);
/// What the computer is called in the state said to its owner.
const MACHINE: &str = "computer";
/// Where the whole-computer install puts the programs (scripts/install-daemon.sh).
const INSTALLED: &str = "/usr/local/lib/remoteman";
/// The unit the install runs as.
const UNIT: &str = "remoteman-update";
/// Where the AppImage is unpacked for its install, in the updates folder.
const UNPACKED: &str = "unpacked";

/// `--updates`, when the command line says it: it decides over what the owner set.
pub static SAID: OnceLock<Mode> = OnceLock::new();

static SHARED: OnceLock<Shared> = OnceLock::new();

struct Shared {
    now: Mutex<Now>,
    wake: Condvar,
    /// The daemon's state folder.
    state: PathBuf,
    /// The whole-computer install's daemon: it looks by itself unless told not to.
    service: bool,
    /// What an install is given, or why this daemon can't install one (asked once at the start).
    install: Result<Installed, String>,
    source: Source,
}

/// Where releases are read from, and what vouches for them.
struct Source {
    page: String,
    files: String,
    /// The release key; empty while remoteman's releases aren't signed.
    key: String,
    /// Plain HTTP may be used: a test's server on this computer.
    http: bool,
}

impl Source {
    fn from_env() -> Source {
        let said = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let page = said("REMOTEMAN_UPDATE_PAGE").unwrap_or_else(|| update::PAGE.into());
        let files = said("REMOTEMAN_UPDATE_FILES").unwrap_or_else(|| update::FILES.into());
        let key = said("REMOTEMAN_UPDATE_KEY").unwrap_or_else(|| update::RELEASE_KEY.into());
        let http = [&page, &files].iter().all(|u| u.starts_with("https://") || local_http(u));
        Source { page, files, key, http }
    }
}

/// An `http://` address on this computer itself.
fn local_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    let host = host.rsplit_once(':').map_or(host, |(h, port)| if port.bytes().all(|b| b.is_ascii_digit()) { h } else { host });
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// What the install of an update is given, so that the daemon starts as now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// `--user`: whose desktop it is.
    pub user: String,
    /// `--login`: `screen` or `key`.
    pub login: String,
    /// `--updates`, which the install doesn't write: kept in the state folder instead.
    pub updates: Option<String>,
}

struct Now {
    state: State,
    /// What the owner set (`updates.json`).
    saved: Mode,
    /// The newest release seen, while it is newer than this daemon.
    newer: Option<Release>,
    asked: Option<Asked>,
    /// When it last looked, in seconds since 1970.
    checked: Option<u64>,
    /// When the install was started.
    started: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Check,
    /// `anyway`: the owner said yes to letting a connected device go.
    Install { anyway: bool },
}

enum Outcome {
    /// The install runs; it restarts this daemon.
    Started,
    /// A device is connected: not now.
    Busy,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn folder(state: &Path) -> PathBuf {
    state.join("updates")
}

fn mode(service: bool, saved: Mode) -> Mode {
    SAID.get().copied().unwrap_or(if service { saved } else { Mode::Off })
}

fn load_saved(state: &Path) -> Mode {
    std::fs::read_to_string(state.join("updates.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("mode").and_then(|m| m.as_str()).and_then(Mode::parse))
        .unwrap_or(Mode::Check)
}

fn save_saved(state: &Path, mode: Mode) -> std::io::Result<()> {
    std::fs::write(state.join("updates.json"), serde_json::json!({ "mode": mode.as_str() }).to_string())
}

/// The daemon's options (its own command line, without the program), as the install writes
/// them, turned into what the install of an update is given. scripts/install-daemon.sh writes
/// `--user NAME --login screen|key` and nothing else; `--updates` is kept apart. Any other
/// option, with its values, would be lost by an update, so they are the error.
pub fn carry(args: &[String]) -> Result<Installed, String> {
    let (mut user, mut login, mut updates) = (None, None, None);
    let mut lost: Vec<String> = Vec::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let mut value = || args.next_if(|v| !v.starts_with("--")).cloned();
        match arg.as_str() {
            "--user" => match value() {
                Some(v) => user = Some(v),
                None => lost.push(arg.clone()),
            },
            "--login" => match value() {
                Some(v) if v == "screen" || v == "key" => login = Some(v),
                v => lost.push(format!("--login {}", v.unwrap_or_default())),
            },
            "--updates" => updates = value(),
            other => {
                let mut said = vec![other.to_string()];
                while let Some(v) = args.next_if(|v| !v.starts_with("--")) {
                    said.push(v.clone());
                }
                lost.push(said.join(" "));
            }
        }
    }
    if !lost.is_empty() {
        let them = if lost.len() == 1 { "it" } else { "them" };
        return Err(format!(
            "the service starts the daemon with {}, which the whole-computer install doesn't write (it writes --user and --login screen|key), so an update would lose {them}: install the update by hand, then put {them} back in remotemand.service",
            lost.join(", ")
        ));
    }
    match (user, login) {
        (Some(user), Some(login)) => Ok(Installed { user, login, updates }),
        _ => Err("the service starts the daemon without --user and --login, as the whole-computer install never does, so it doesn't install updates".into()),
    }
}

/// Can this daemon install an update, and with what? Only the whole-computer install's: root,
/// started by systemd, from /usr/local/lib/remoteman, with options its install writes again.
fn installable() -> Result<Installed, String> {
    if !whole_computer() {
        return Err("this daemon isn't the whole-computer install's service, so it doesn't install updates; install one from https://remoteman.ruxn.com/".into());
    }
    let exe = std::env::current_exe().map_err(|e| format!("where this program is: {e}"))?;
    if exe != Path::new(INSTALLED).join("remotemand") {
        return Err(format!("{} isn't where the whole-computer install puts it ({INSTALLED}), so it doesn't install updates", exe.display()));
    }
    if !Path::new("/usr/bin/systemd-run").exists() {
        return Err("there is no /usr/bin/systemd-run to run the install with".into());
    }
    carry(&std::env::args().skip(1).collect::<Vec<_>>())
}

/// Root, and started by systemd.
fn whole_computer() -> bool {
    // SAFETY: no arguments, no state.
    let root = unsafe { libc::geteuid() } == 0;
    root && std::env::var_os("INVOCATION_ID").is_some()
}

/// Start looking for updates, for as long as `host` lives. Says how the last update went, and
/// deletes downloads that are done with.
pub fn start(state: PathBuf, host: Weak<Host>) {
    let dir = folder(&state);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("updates: {} can't be made ({e}); none can be downloaded", dir.display());
    }
    let service = whole_computer();
    let first = take_pending(&dir).unwrap_or(State::NotYet);
    clean(&dir, None);
    let _ = std::fs::remove_dir_all(dir.join(UNPACKED));
    let saved = load_saved(&state);
    let source = Source::from_env();
    let shared = Shared { now: Mutex::new(Now { state: first, saved, newer: None, asked: None, checked: None, started: None }), wake: Condvar::new(), state, service, install: installable(), source };
    let m = mode(service, saved);
    if shared.source.page != update::PAGE || shared.source.files != update::FILES || shared.source.key != update::RELEASE_KEY {
        tracing::warn!(page = shared.source.page, files = shared.source.files, signed = !shared.source.key.is_empty(), "updates: from another source than remoteman's (REMOTEMAN_UPDATE_*), for a test");
    }
    match &shared.install {
        Ok(i) => tracing::info!(mode = m.as_str(), user = i.user, login = i.login, signed = !shared.source.key.is_empty(), "updates: looked for {}", if m == Mode::Off { "only when asked" } else { "by this daemon itself" }),
        Err(why) => tracing::info!(mode = m.as_str(), "updates: {why}"),
    }
    if SHARED.set(shared).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("updates".into()).spawn(move || watch(SHARED.get().unwrap(), host));
    if let Err(e) = spawned {
        tracing::warn!("updates: couldn't start looking for them: {e}");
    }
}

fn set_state(s: &Shared, state: State) {
    let mut now = s.now.lock().unwrap();
    if now.state != state {
        match &state {
            State::Failed(_) => tracing::warn!("updates: {}", state.words(&Version::this(), MACHINE)),
            _ => tracing::info!("updates: {}", state.words(&Version::this(), MACHINE)),
        }
        now.state = state;
    }
}

fn watch(s: &'static Shared, host: Weak<Host>) {
    let mut next_check = Instant::now() + FIRST;
    let mut retry: Option<Instant> = None;
    // The version an update that installs by itself said it waits for the device with.
    let mut waiting: Option<Version> = None;
    loop {
        let asked = {
            let mut now = s.now.lock().unwrap();
            loop {
                if let Some(asked) = now.asked.take() {
                    break Some(asked);
                }
                let left = retry.map_or(next_check, |r| r.min(next_check)).saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break None;
                }
                now = s.wake.wait_timeout(now, left).unwrap().0;
            }
        };
        if host.strong_count() == 0 {
            return;
        }
        retry = None;
        let (saved, started) = {
            let now = s.now.lock().unwrap();
            (now.saved, if matches!(now.state, State::Installing(_)) { now.started } else { None })
        };
        // An install that runs ends this daemon. Still here: it is running yet, or it failed
        // before it restarted this daemon.
        if let Some(started) = started {
            if running(UNIT) && started.elapsed() < INSTALL_LIMIT {
                retry = Some(Instant::now() + INSTALL_WAIT);
                continue;
            }
            set_state(s, take_pending(&folder(&s.state)).unwrap_or_else(|| State::Failed("the update ended without installing".into())));
        }
        let mode = mode(s.service, saved);
        if asked.is_some() || (Instant::now() >= next_check && mode != Mode::Off) {
            next_check = Instant::now() + if check(s, asked.is_some()) { EVERY } else { AGAIN };
        } else if Instant::now() >= next_check {
            next_check = Instant::now() + EVERY;
        }
        let Some(release) = s.now.lock().unwrap().newer.clone() else { continue };
        let anyway = asked == Some(Asked::Install { anyway: true });
        if !matches!(asked, Some(Asked::Install { .. })) && mode != Mode::Install {
            continue;
        }
        if let Err(why) = &s.install {
            if asked.is_some() {
                set_state(s, State::Failed(why.clone()));
            }
            continue;
        }
        match install(s, &host, &release, anyway) {
            Ok(Outcome::Started) => retry = Some(Instant::now() + INSTALL_WAIT),
            Ok(Outcome::Busy) => {
                if waiting.as_ref() != Some(&release.version) {
                    tracing::info!("updates: {} is installed once no device is connected", release.version);
                    waiting = Some(release.version.clone());
                }
                retry = Some(Instant::now() + DEVICE_WAIT);
            }
            Err(why) => set_state(s, State::Failed(why)),
        }
    }
}

/// Look at the download page. Whether it could be read. A check the owner asked for says what
/// it found even right after an update; one of the daemon's own leaves "updated from" standing.
fn check(s: &Shared, asked: bool) -> bool {
    let before = s.now.lock().unwrap().state.clone();
    set_state(s, State::Checking);
    let found = fetch_text(&s.source, &s.source.page, 2 << 20, 30).and_then(|html| update::newest_on_page(&html, &s.source.files, &LINUX_HOST));
    s.now.lock().unwrap().checked = Some(unix_now());
    match found {
        Ok(release) if release.version > Version::this() => {
            let version = release.version.clone();
            s.now.lock().unwrap().newer = Some(release);
            set_state(s, State::Available(version));
            true
        }
        Ok(release) => {
            s.now.lock().unwrap().newer = None;
            // "Updated from" stays until there is news, or the owner asks.
            set_state(s, if matches!(before, State::Updated(_)) && !asked { before } else { State::UpToDate(release.version) });
            true
        }
        Err(why) => {
            set_state(s, State::Failed(format!("couldn't look for updates: {why}")));
            false
        }
    }
}

/// Is a device connected (the one being served, or one that joined it)?
fn connected(host: &Host) -> bool {
    host.link().is_some() || host.devices().iter().any(|d| d.connected)
}

/// Whether a unit is active (or on its way to it).
fn running(unit: &str) -> bool {
    Command::new("systemctl").args(["is-active", "--quiet", unit]).status().is_ok_and(|s| s.success())
}

/// Download `release`, check it, and start its install.
fn install(s: &Shared, host: &Weak<Host>, release: &Release, anyway: bool) -> Result<Outcome, String> {
    let installed = s.install.clone()?;
    let v = &release.version;
    let busy = || host.upgrade().is_some_and(|h| connected(&h));
    if busy() && !anyway {
        return Ok(Outcome::Busy);
    }
    if running(UNIT) {
        return Err(format!("{UNIT}.service runs already"));
    }
    let file = download(s, release)?;
    // The download takes a while: a device may have come meanwhile.
    if let Some(h) = host.upgrade()
        && connected(&h)
    {
        if !anyway {
            set_state(s, State::Available(v.clone()));
            return Ok(Outcome::Busy);
        }
        h.close_client(&format!("This computer's remoteman host is being updated to {v}. It is back in a minute or two."));
        tracing::info!("updates: the connected device was let go for the update, as the owner said");
    }
    // What the install can't be given, kept where the next daemon reads it.
    if let Some(m) = installed.updates.as_deref().and_then(Mode::parse)
        && let Err(e) = save_saved(&s.state, m)
    {
        return Err(format!("--updates {} couldn't be kept for after the update: {e}", m.as_str()));
    }
    let dir = folder(&s.state);
    let pending = serde_json::json!({ "from": Version::this().to_string(), "to": v.to_string() });
    std::fs::write(dir.join("pending.json"), pending.to_string()).map_err(|e| format!("{}: {e}", dir.join("pending.json").display()))?;
    let log = dir.join("update.log");
    // The AppImage is unpacked here (`--appimage-extract`) rather than mounted, which needs no
    // FUSE; its runtime's own extract-and-run leaves a copy in /tmp. The next daemon deletes it.
    let unpacked = dir.join(UNPACKED);
    let _ = std::fs::remove_dir_all(&unpacked);
    std::fs::create_dir_all(&unpacked).map_err(|e| format!("{}: {e}", unpacked.display()))?;
    // A unit of its own: the install restarts this daemon's, which would end it there.
    let said = Command::new("/usr/bin/systemd-run")
        .arg(format!("--unit={UNIT}"))
        .args(["--collect", "--quiet", "--no-block", "--description=remoteman host: an update"])
        .arg(format!("--working-directory={}", unpacked.display()))
        .arg(format!("--property=StandardOutput=append:{}", log.display()))
        .arg(format!("--property=StandardError=append:{}", log.display()))
        .arg(format!("--property=RuntimeMaxSec={}", INSTALL_LIMIT.as_secs()))
        .arg(format!("--setenv=SUDO_USER={}", installed.user))
        .arg(format!("--setenv=RM_APPIMAGE={}", file.display()))
        .args(["--", "/bin/sh", "-c", "set -e; \"$0\" --appimage-extract >/dev/null; exec ./squashfs-root/AppRun install \"$1\""])
        .arg(&file)
        .arg(&installed.login)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("systemd-run couldn't be run: {e}"))?;
    if !said.status.success() {
        let _ = std::fs::remove_file(dir.join("pending.json"));
        return Err(format!("systemd-run: {}", String::from_utf8_lossy(&said.stderr).trim()));
    }
    tracing::info!(appimage = %file.display(), user = installed.user, login = installed.login, "updates: the install runs ({UNIT}.service, its output in {}); it restarts this daemon", log.display());
    {
        let mut now = s.now.lock().unwrap();
        now.started = Some(Instant::now());
    }
    set_state(s, State::Installing(v.clone()));
    Ok(Outcome::Started)
}

/// The AppImage, from `updates` if it is there already, checked against its `.sha256` (and the
/// signature over that, once releases are signed), and made runnable by root alone.
fn download(s: &Shared, release: &Release) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder(&s.state);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    set_state(s, State::Downloading(release.version.clone()));
    let sums = fetch_text(&s.source, &release.sha256_url(), 4096, 30)?;
    if !s.source.key.is_empty() {
        let signature = fetch_text(&s.source, &release.signature_url(), 4096, 30)?;
        update::signed(&sums, &signature, &s.source.key, &release.file)?;
    }
    let want = update::sha256_of(&sums, &release.file)?;
    let file = dir.join(&release.file);
    if file.exists() && update::hash(&file).ok().as_deref() == Some(want.as_str()) {
        tracing::info!("updates: {} was downloaded already", release.file);
    } else {
        let part = dir.join(format!("{}.part", release.file));
        let _ = std::fs::remove_file(&part);
        fetch(&s.source, &release.url, Some(&part), 1 << 30, 30 * 60)?;
        let got = update::hash(&part)?;
        if got != want {
            let _ = std::fs::remove_file(&part);
            return Err(format!("{} doesn't match the SHA-256 published beside it ({got}, not {want}): deleted, not run", release.file));
        }
        let _ = std::fs::remove_file(&file);
        std::fs::rename(&part, &file).map_err(|e| format!("{}: {e}", file.display()))?;
        tracing::info!(sha256 = want, signed = !s.source.key.is_empty(), "updates: {} downloaded and checked", release.file);
    }
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", file.display()))?;
    clean(&dir, Some(&release.file));
    Ok(file)
}

/// Delete the downloads that are done with (`update::stale`).
fn clean(dir: &Path, keep: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let names: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    for name in update::stale(&names, &LINUX_HOST, &Version::this(), keep) {
        match std::fs::remove_file(dir.join(&name)) {
            Ok(()) => tracing::info!("updates: {name} deleted"),
            Err(e) => tracing::warn!("updates: {name} couldn't be deleted: {e}"),
        }
    }
}

/// Fetch `url` with the system's curl (HTTPS only, on redirects too): into `out`, or returned.
/// At most `max` bytes and `seconds` long.
fn fetch(source: &Source, url: &str, out: Option<&Path>, max: u64, seconds: u64) -> Result<Vec<u8>, String> {
    let http = source.http && local_http(url);
    if !url.starts_with("https://") && !http {
        return Err(format!("{url}: only HTTPS is used"));
    }
    let curl = ["/usr/bin/curl", "/bin/curl"].into_iter().map(Path::new).find(|p| p.exists()).ok_or("curl isn't installed (/usr/bin/curl)")?;
    let mut command = Command::new(curl);
    let proto = if http { "=http" } else { "=https" };
    command
        .args(["--silent", "--show-error", "--fail", "--location", "--max-redirs", "5", "--proto", proto, "--proto-redir", proto])
        .args(["--max-filesize", &max.to_string(), "--max-time", &seconds.to_string()])
        .stdin(Stdio::null());
    if !http {
        command.arg("--tlsv1.2");
    }
    if let Some(out) = out {
        command.arg("--output").arg(out);
    }
    let said = command.arg(url).output().map_err(|e| format!("{} couldn't be run: {e}", curl.display()))?;
    if !said.status.success() {
        let why = String::from_utf8_lossy(&said.stderr).trim().to_string();
        return Err(format!("{url}: {} (curl ended with {})", if why.is_empty() { "no answer" } else { &why }, said.status.code().unwrap_or(-1)));
    }
    if said.stdout.len() as u64 > max {
        return Err(format!("{url}: more than {max} bytes"));
    }
    Ok(said.stdout)
}

fn fetch_text(source: &Source, url: &str, max: u64, seconds: u64) -> Result<String, String> {
    String::from_utf8(fetch(source, url, None, max, seconds)?).map_err(|_| format!("{url}: not text"))
}

/// What the update that was being installed came to, as a state to say: installed (this daemon
/// is the new one), or not. Taken: the file goes.
fn take_pending(dir: &Path) -> Option<State> {
    let path = dir.join("pending.json");
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    let to = Version::parse(&s("to"))?;
    if to == Version::this() {
        Version::parse(&s("from")).map(State::Updated)
    } else {
        Some(State::Failed(format!("the update to {to} didn't install (its output: {})", dir.join("update.log").display())))
    }
}

/// `ctl update [check | install [anyway]]`.
pub fn answer(host: &Host, what: Option<&str>, more: Option<&str>) -> String {
    let Some(s) = SHARED.get() else { return "this daemon doesn't look for updates\n".into() };
    match (what, more) {
        (None | Some("status"), _) => format!("{}\n", s.now.lock().unwrap().state.words(&Version::this(), MACHINE)),
        (Some("check"), None) => {
            ask(s, Asked::Check);
            "ok\n".into()
        }
        (Some("install"), anyway @ (None | Some("anyway"))) => {
            if let Err(why) = &s.install {
                return format!("{why}\n");
            }
            if matches!(s.now.lock().unwrap().state, State::Installing(_)) {
                return "an update is being installed\n".into();
            }
            if anyway.is_none() && connected(host) {
                return "a device is connected: `update install anyway` lets it go and installs\n".into();
            }
            ask(s, Asked::Install { anyway: anyway.is_some() });
            "ok\n".into()
        }
        _ => "update [check | install [anyway]]\n".into(),
    }
}

fn ask(s: &Shared, asked: Asked) {
    let mut now = s.now.lock().unwrap();
    // Installing is more than looking, and the owner's yes to letting a device go stands.
    now.asked = Some(match (now.asked, asked) {
        (Some(Asked::Install { anyway: a }), Asked::Install { anyway: b }) => Asked::Install { anyway: a || b },
        (Some(Asked::Install { anyway }), Asked::Check) => Asked::Install { anyway },
        (_, asked) => asked,
    });
    s.wake.notify_one();
}

/// `ctl set updates off|check|install`: whether this daemon looks by itself, and installs too.
pub fn set(word: &str) -> String {
    let Some(mode) = Mode::parse(word) else { return "set updates off|check|install\n".into() };
    let Some(s) = SHARED.get() else { return "this daemon doesn't look for updates\n".into() };
    if let Some(said) = SAID.get() {
        return format!("this daemon was started with --updates {}, which decides this\n", said.as_str());
    }
    s.now.lock().unwrap().saved = mode;
    s.wake.notify_one();
    tracing::info!(mode = mode.as_str(), "updates: set by the owner");
    match save_saved(&s.state, mode) {
        Ok(()) => "ok\n".into(),
        Err(e) => format!("done, but it won't be remembered: {e}\n"),
    }
}

/// For `owner`: how updates stand.
pub fn status() -> serde_json::Value {
    let Some(s) = SHARED.get() else { return serde_json::Value::Null };
    let now = s.now.lock().unwrap();
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "mode": mode(s.service, now.saved).as_str(),
        "said": SAID.get().is_some(),
        "state": now.state.key(),
        "words": now.state.words(&Version::this(), MACHINE),
        "newer": now.newer.as_ref().map(|r| r.version.to_string()),
        "checked": now.checked,
        "can_install": s.install.is_ok(),
        "why_not": s.install.as_ref().err(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carried(line: &str) -> Result<Installed, String> {
        carry(&line.split(' ').filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn the_installs_options_are_carried() {
        // As scripts/install-daemon.sh writes the service's command line.
        assert_eq!(carried("--user seko --login screen").unwrap(), Installed { user: "seko".into(), login: "screen".into(), updates: None });
        assert_eq!(carried("--login key --user ann --updates install").unwrap(), Installed { user: "ann".into(), login: "key".into(), updates: Some("install".into()) });
    }

    #[test]
    fn options_the_install_cant_take_stop_the_update() {
        let why = carried("--user seko --login screen --listen 0.0.0.0:7792 --pair").unwrap_err();
        assert!(why.contains("--listen 0.0.0.0:7792, --pair") && why.contains("lose them"), "{why}");
        assert!(carried("--user seko --login off").unwrap_err().contains("--login off"));
        assert!(carried("--user seko").unwrap_err().contains("without --user and --login"));
        assert!(carried("").is_err());
    }

    #[test]
    fn plain_http_only_to_this_computer() {
        assert!(local_http("http://127.0.0.1:8000/"));
        assert!(local_http("http://localhost/remoteman/"));
        assert!(local_http("http://[::1]:8000/x"));
        assert!(!local_http("http://example.com/"));
        assert!(!local_http("http://127.0.0.1.example.com/"));
        assert!(!local_http("https://127.0.0.1/"));
    }

    #[test]
    fn a_pending_update_is_said_once() {
        let dir = std::env::temp_dir().join(format!("remoteman-daemon-updates-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let this = Version::this().to_string();
        std::fs::write(dir.join("pending.json"), serde_json::json!({ "from": "0.0.1", "to": this }).to_string()).unwrap();
        assert_eq!(take_pending(&dir), Some(State::Updated(Version::parse("0.0.1").unwrap())));
        assert_eq!(take_pending(&dir), None);
        std::fs::write(dir.join("pending.json"), serde_json::json!({ "from": this, "to": "999.0.0" }).to_string()).unwrap();
        assert!(matches!(take_pending(&dir), Some(State::Failed(why)) if why.contains("999.0.0") && why.contains("update.log")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
