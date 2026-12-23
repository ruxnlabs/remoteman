//! In-app updates for the Windows viewer (`remoteman-viewer-setup-X.Y.Z.exe`).
//!
//! Checks `https://remoteman.ruxn.com/` for the newest `remoteman-viewer-setup-X.Y.Z.exe` a
//! minute after startup and every 12 hours after that (1 hour retry after a failed check), or
//! on demand from Settings > Updates. Downloads are fetched via System32's `curl.exe` over HTTPS
//! only, verified against the Ed25519 signature (`NAME.sha256.sig`) using
//! `remoteman_update::RELEASE_KEY`, and SHA-256 checked both after download and immediately before
//! launching the installer.
//!
//! Only per-user installs created by `remoteman-viewer-setup.exe` (identified by `uninstall.exe`
//! next to `remoteman.exe` and not running inside an MSIX package) can install updates in place.
//! When installing, the viewer writes `<state>\updates\pending.json`, spawns the installer with
//! `--silent --log <state>\updates\setup.log`, and exits cleanly so the installer can replace
//! the files and relaunch `remoteman.exe`.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use remoteman_update::{FILES, PAGE, RELEASE_KEY, Release, State, Version, WINDOWS_VIEWER, hash, newest_on_page, sha256_of, signed, stale};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

const WM_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
const FIRST: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(12 * 3600);
const AGAIN: Duration = Duration::from_secs(3600);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

static SHARED: OnceLock<Mutex<Option<Arc<Shared>>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<Arc<Shared>>> {
    SHARED.get_or_init(|| Mutex::new(None))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Prefs {
    look: bool,
    auto: bool,
    put_away: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { look: true, auto: false, put_away: String::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Pending {
    from: String,
    to: String,
    log: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Check,
    Install,
}

struct Now {
    state: State,
    prefs: Prefs,
    newer: Option<Release>,
    asked: Option<Asked>,
    checked: Option<u64>,
    install_failed: bool,
    after_session: bool,
    stop: bool,
}

struct Shared {
    now: Mutex<Now>,
    wake: Condvar,
    state_dir: PathBuf,
    hwnd: isize,
    automatic: bool,
    install: Result<PathBuf, String>,
    live: AtomicBool,
    quit_requested: AtomicBool,
}

fn current() -> Version {
    std::env::var("REMOTEMAN_PRETEND_VERSION").ok().and_then(|s| Version::parse(&s)).unwrap_or_else(Version::this)
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32")
}

fn updates_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("updates")
}

fn prefs_path(state_dir: &Path) -> PathBuf {
    state_dir.join("updates.json")
}

fn pending_path(state_dir: &Path) -> PathBuf {
    updates_dir(state_dir).join("pending.json")
}

fn load_prefs(state_dir: &Path) -> Prefs {
    let Ok(text) = std::fs::read_to_string(prefs_path(state_dir)) else { return Prefs::default() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return Prefs::default() };
    Prefs {
        look: v.get("look").and_then(serde_json::Value::as_bool).unwrap_or(true),
        auto: v.get("auto").and_then(serde_json::Value::as_bool).unwrap_or(false),
        put_away: v.get("put_away").and_then(serde_json::Value::as_str).unwrap_or_default().to_string(),
    }
}

fn save_prefs(state_dir: &Path, prefs: &Prefs) {
    let _ = std::fs::create_dir_all(state_dir);
    let text = serde_json::json!({
        "look": prefs.look,
        "auto": prefs.auto,
        "put_away": prefs.put_away,
    })
    .to_string();
    let _ = std::fs::write(prefs_path(state_dir), text);
}

fn is_packaged() -> bool {
    let mut length = 0u32;
    // SAFETY: queries whether the current process has an MSIX package identity.
    unsafe { GetCurrentPackageFamilyName(&mut length, None).0 != 15700 && length > 0 }
}

fn installable() -> Result<PathBuf, String> {
    if is_packaged() {
        return Err("remoteman was installed from Microsoft Store, so Microsoft Store handles its updates.".into());
    }
    let exe = std::env::current_exe().map_err(|e| format!("where this program is: {e}"))?;
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    if !dir.join("uninstall.exe").exists() {
        return Err("This copy of remoteman wasn't installed by remoteman's installer, so it can't install updates itself. Install from https://remoteman.ruxn.com/ to enable automatic updates.".into());
    }
    Ok(dir)
}

fn take_pending(state_dir: &Path, this: &Version) -> Option<State> {
    let path = pending_path(state_dir);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
    let pending = Pending { from: s("from"), to: s("to"), log: s("log") };
    evaluate_pending(&pending, this)
}

fn evaluate_pending(pending: &Pending, this: &Version) -> Option<State> {
    let from = Version::parse(&pending.from)?;
    if *this > from {
        return Some(State::Updated(from));
    }
    if *this == from {
        let reason = std::fs::read_to_string(&pending.log)
            .ok()
            .and_then(|t| t.lines().rev().find_map(|l| l.split_once("FAILED: ").map(|(_, why)| why.trim().to_string())));
        let msg = match reason {
            Some(why) if !why.is_empty() => format!("the update to {} didn't install: {why}", pending.to),
            _ => format!("the update to {} didn't install", pending.to),
        };
        return Some(State::Failed(msg));
    }
    None
}

fn wake_ui(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    // SAFETY: posts a custom wake message to the engine's message-only window.
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
    }
}

fn set_state(s: &Shared, state: State, install_failed: Option<bool>) {
    let changed = {
        let mut now = s.now.lock().unwrap();
        let mut dirty = false;
        if now.state != state {
            now.state = state;
            dirty = true;
        }
        if let Some(failed) = install_failed
            && now.install_failed != failed
        {
            now.install_failed = failed;
            dirty = true;
        }
        dirty
    };
    if changed {
        wake_ui(s.hwnd);
    }
}

fn clean(dir: &Path, keep: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let names: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    let this = current();
    for name in stale(&names, &WINDOWS_VIEWER, &this, keep) {
        let _ = std::fs::remove_file(dir.join(&name));
    }
}

/// Start the Windows viewer updater worker thread.
pub fn start(state_dir: PathBuf, hwnd: isize, automatic: bool) {
    let mut guard = slot().lock().unwrap();
    if guard.is_some() {
        return;
    }
    let dir = updates_dir(&state_dir);
    let _ = std::fs::create_dir_all(&dir);
    let this = current();
    let first = take_pending(&state_dir, &this).unwrap_or(State::NotYet);
    clean(&dir, None);
    let prefs = load_prefs(&state_dir);
    let shared = Arc::new(Shared {
        now: Mutex::new(Now {
            state: first,
            prefs,
            newer: None,
            asked: None,
            checked: None,
            install_failed: false,
            after_session: false,
            stop: false,
        }),
        wake: Condvar::new(),
        state_dir,
        hwnd,
        automatic,
        install: installable(),
        live: AtomicBool::new(false),
        quit_requested: AtomicBool::new(false),
    });
    *guard = Some(shared.clone());
    drop(guard);
    let _ = std::thread::Builder::new().name("viewer-updates".into()).spawn(move || watch(shared));
}

/// Stop the updater worker thread cleanly.
pub fn stop() {
    let shared = slot().lock().unwrap().take();
    if let Some(s) = shared {
        s.now.lock().unwrap().stop = true;
        s.wake.notify_one();
    }
}

/// Update whether a viewer session is currently live. When transitioning from live to idle,
/// wake the worker if an install is waiting to run after the session.
pub fn set_live(live: bool) {
    let Some(s) = slot().lock().unwrap().clone() else { return };
    let was = s.live.swap(live, Ordering::Relaxed);
    if was && !live {
        let should_wake = {
            let now = s.now.lock().unwrap();
            now.newer.is_some() && (now.after_session || (now.prefs.look && now.prefs.auto && s.automatic))
        };
        if should_wake {
            s.wake.notify_one();
        }
    }
}

/// Returns true once after the updater spawns the silent installer and wants the app to exit.
pub fn take_quit_requested() -> bool {
    let Some(s) = slot().lock().unwrap().clone() else { return false };
    s.quit_requested.swap(false, Ordering::Relaxed)
}

/// Trigger an immediate update check.
pub fn check() {
    let Some(s) = slot().lock().unwrap().clone() else { return };
    let mut now = s.now.lock().unwrap();
    if matches!(now.state, State::Checking | State::Downloading(_) | State::Installing(_)) {
        return;
    }
    now.asked = Some(Asked::Check);
    s.wake.notify_one();
}

/// Request installing the discovered update. Returns `false` if a session is live (the install
/// is queued until the session ends).
pub fn request_install(idle: bool) -> bool {
    let Some(s) = slot().lock().unwrap().clone() else { return true };
    let mut now = s.now.lock().unwrap();
    if now.newer.is_none() || matches!(now.state, State::Downloading(_) | State::Installing(_)) {
        return true;
    }
    if !idle || s.live.load(Ordering::Relaxed) {
        now.after_session = true;
        return false;
    }
    now.after_session = false;
    now.asked = Some(Asked::Install);
    s.wake.notify_one();
    true
}

/// Dismiss the sidebar update notice for the currently available version.
pub fn put_away() {
    let Some(s) = slot().lock().unwrap().clone() else { return };
    {
        let mut now = s.now.lock().unwrap();
        let Some(r) = now.newer.as_ref() else { return };
        now.prefs.put_away = r.version.to_string();
        save_prefs(&s.state_dir, &now.prefs);
    }
    wake_ui(s.hwnd);
}

/// Toggle automatic update checking.
pub fn toggle_look() {
    let Some(s) = slot().lock().unwrap().clone() else { return };
    {
        let mut now = s.now.lock().unwrap();
        now.prefs.look = !now.prefs.look;
        save_prefs(&s.state_dir, &now.prefs);
        if now.prefs.look && now.newer.is_none() && !matches!(now.state, State::Checking | State::Downloading(_) | State::Installing(_)) {
            now.asked = Some(Asked::Check);
        }
        s.wake.notify_one();
    }
    wake_ui(s.hwnd);
}

/// Toggle automatic update installation when no session is running.
pub fn toggle_auto() {
    let Some(s) = slot().lock().unwrap().clone() else { return };
    {
        let mut now = s.now.lock().unwrap();
        now.prefs.auto = !now.prefs.auto;
        save_prefs(&s.state_dir, &now.prefs);
        if now.prefs.auto && now.prefs.look && now.newer.is_some() && !s.live.load(Ordering::Relaxed) {
            s.wake.notify_one();
        }
    }
    wake_ui(s.hwnd);
}

/// JSON object passed at `settings.updates` to `crates/remoteman-viewer-app`.
pub fn state_json(live: bool) -> serde_json::Value {
    let this = current();
    let Some(s) = slot().lock().unwrap().clone() else {
        let why = installable().err().unwrap_or_default();
        return serde_json::json!({
            "mac": false,
            "windows": true,
            "version": this.to_string(),
            "newer": "",
            "ready": "",
            "downloading": false,
            "installing": false,
            "failed": false,
            "busy": false,
            "can": why.is_empty(),
            "why": why,
            "words": "Not looked for yet.",
            "mode": "off",
            "look": true,
            "auto": false,
            "live": live,
            "sidebar_notice": false,
        });
    };
    let now = s.now.lock().unwrap();
    build_state_json(&this, &now, &s.install, live)
}

fn build_state_json(this: &Version, now: &Now, install: &Result<PathBuf, String>, live: bool) -> serde_json::Value {
    let newer = now.newer.as_ref().map(|r| r.version.to_string()).unwrap_or_default();
    let downloading = matches!(now.state, State::Downloading(_));
    let installing = matches!(now.state, State::Installing(_));
    let busy = matches!(now.state, State::Checking | State::Downloading(_) | State::Installing(_));
    let failed = matches!(now.state, State::Failed(_)) || now.install_failed;
    let can = install.is_ok();
    let why = install.as_ref().err().cloned().unwrap_or_default();
    let sidebar_notice = !newer.is_empty() && (now.prefs.put_away != newer || busy || now.install_failed);
    let mut words = sentence(&now.state.words(this, "PC"));
    if let Some(when) = now.checked {
        words.push_str(&format!(" Looked {}.", format_clock(when)));
    }
    serde_json::json!({
        "mac": false,
        "windows": true,
        "version": this.to_string(),
        "newer": newer,
        "ready": "",
        "downloading": downloading,
        "installing": installing,
        "failed": failed,
        "busy": busy,
        "can": can,
        "why": why,
        "words": words,
        "mode": if now.prefs.look { "auto" } else { "off" },
        "look": now.prefs.look,
        "auto": now.prefs.auto,
        "live": live,
        "sidebar_notice": sidebar_notice,
    })
}

fn sentence(raw: &str) -> String {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else { return String::new() };
    let mut out = first.to_uppercase().collect::<String>() + chars.as_str();
    if !out.ends_with('.') && !out.ends_with('…') {
        out.push('.');
    }
    out
}

fn format_clock(unix: u64) -> String {
    let mins_day = (unix % 86_400) / 60;
    format!("{:02}:{:02} UTC", mins_day / 60, mins_day % 60)
}

fn watch(s: Arc<Shared>) {
    let mut next_check = Instant::now() + FIRST;
    let mut retry: Option<Instant> = None;
    loop {
        let asked = {
            let mut now = s.now.lock().unwrap();
            loop {
                if now.stop {
                    return;
                }
                if let Some(asked) = now.asked.take() {
                    break Some(asked);
                }
                let idle_now = !s.live.load(Ordering::Relaxed);
                if idle_now && now.newer.is_some() && (now.after_session || (s.automatic && now.prefs.look && now.prefs.auto)) && s.install.is_ok() {
                    now.after_session = false;
                    break Some(Asked::Install);
                }
                let target = retry.map_or(next_check, |r| r.min(next_check));
                let left = target.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break None;
                }
                now = s.wake.wait_timeout(now, left).unwrap().0;
            }
        };
        retry = None;
        let (look, auto, after_session) = {
            let now = s.now.lock().unwrap();
            (now.prefs.look, now.prefs.auto, now.after_session)
        };
        let do_check = asked.is_some() || (s.automatic && look && Instant::now() >= next_check);
        if do_check && asked != Some(Asked::Install) {
            next_check = Instant::now() + if do_check_now(&s, asked.is_some()) { EVERY } else { AGAIN };
        } else if Instant::now() >= next_check {
            next_check = Instant::now() + EVERY;
        }
        let release = s.now.lock().unwrap().newer.clone();
        let Some(release) = release else { continue };
        let want_install = asked == Some(Asked::Install) || after_session || (s.automatic && look && auto);
        if !want_install {
            continue;
        }
        if s.live.load(Ordering::Relaxed) {
            continue;
        }
        if let Err(why) = &s.install {
            if asked == Some(Asked::Install) {
                set_state(&s, State::Failed(why.clone()), Some(true));
            }
            continue;
        }
        if s.now.lock().unwrap().stop {
            return;
        }
        match download_and_run(&s, &release) {
            Ok(true) => {
                // Installer launched; wait for the process to exit.
                return;
            }
            Ok(false) => {
                // A session started during download; wait until it ends.
                set_state(&s, State::Available(release.version.clone()), Some(false));
                retry = Some(Instant::now() + Duration::from_secs(30));
            }
            Err(why) => {
                s.now.lock().unwrap().after_session = false;
                set_state(&s, State::Failed(why), Some(true));
            }
        }
    }
}

fn do_check_now(s: &Shared, asked: bool) -> bool {
    let before = s.now.lock().unwrap().state.clone();
    set_state(s, State::Checking, Some(false));
    let found = fetch_text(PAGE, 2 << 20, 30).and_then(|html| newest_on_page(&html, FILES, &WINDOWS_VIEWER));
    s.now.lock().unwrap().checked = Some(unix_now());
    let this = current();
    match found {
        Ok(release) if release.version > this => {
            let v = release.version.clone();
            s.now.lock().unwrap().newer = Some(release);
            set_state(s, State::Available(v), Some(false));
            true
        }
        Ok(release) => {
            s.now.lock().unwrap().newer = None;
            let next = if matches!(before, State::Updated(_)) && !asked { before } else { State::UpToDate(release.version) };
            set_state(s, next, Some(false));
            true
        }
        Err(why) => {
            set_state(s, State::Failed(format!("couldn't look for updates: {why}")), Some(false));
            false
        }
    }
}

/// Download, verify signature + SHA-256, and spawn `remoteman-viewer-setup-X.Y.Z.exe --silent`.
/// Returns `Ok(true)` if installer launched, `Ok(false)` if a session became active before launch.
fn download_and_run(s: &Shared, release: &Release) -> Result<bool, String> {
    let dir = updates_dir(&s.state_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    set_state(s, State::Downloading(release.version.clone()), Some(false));

    let sums = fetch_text(&release.sha256_url(), 4096, 30)?;
    if !RELEASE_KEY.is_empty() {
        let signature = fetch_text(&release.signature_url(), 4096, 30)?;
        signed(&sums, &signature, RELEASE_KEY, &release.file)?;
    }
    let want = sha256_of(&sums, &release.file)?;
    let installer = dir.join(&release.file);
    if !(installer.exists() && hash(&installer).ok().as_deref() == Some(want.as_str())) {
        let part = dir.join(format!("{}.part", release.file));
        let _ = std::fs::remove_file(&part);
        fetch(&release.url, Some(&part), 512 << 20, 30 * 60)?;
        let got = hash(&part)?;
        if got != want {
            let _ = std::fs::remove_file(&part);
            return Err(format!("{} doesn't match the SHA-256 published beside it ({got}, not {want}): deleted, not run", release.file));
        }
        let _ = std::fs::remove_file(&installer);
        std::fs::rename(&part, &installer).map_err(|e| format!("{}: {e}", installer.display()))?;
    }
    clean(&dir, Some(&release.file));

    if s.live.load(Ordering::Relaxed) || s.now.lock().unwrap().stop {
        return Ok(false);
    }

    // Re-hash immediately before spawning the installer.
    let final_hash = hash(&installer)?;
    if final_hash != want {
        return Err(format!("{} changed since it was checked ({final_hash}, not {want}): not run", installer.display()));
    }

    let log_path = dir.join("setup.log");
    let _ = std::fs::remove_file(&log_path);
    let pending = serde_json::json!({
        "from": current().to_string(),
        "to": release.version.to_string(),
        "log": log_path.display().to_string(),
    });
    let _ = std::fs::write(pending_path(&s.state_dir), pending.to_string());

    set_state(s, State::Installing(release.version.clone()), Some(false));

    let mut command = Command::new(&installer);
    command.arg("--silent").arg("--log").arg(&log_path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let spawned = command
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP).spawn());
    if let Err(e) = spawned {
        let _ = std::fs::remove_file(pending_path(&s.state_dir));
        return Err(format!("{} couldn't be started: {e}", installer.display()));
    }

    s.quit_requested.store(true, Ordering::Relaxed);
    wake_ui(s.hwnd);
    Ok(true)
}

fn fetch(url: &str, out: Option<&Path>, max: u64, seconds: u64) -> Result<Vec<u8>, String> {
    if !url.starts_with("https://") {
        return Err(format!("{url}: only HTTPS is used"));
    }
    let curl = system32().join("curl.exe");
    let mut command = Command::new(&curl);
    command
        .args(["--silent", "--show-error", "--fail", "--location", "--max-redirs", "5", "--proto", "=https", "--proto-redir", "=https", "--tlsv1.2"])
        .args(["--max-filesize", &max.to_string(), "--max-time", &seconds.to_string()])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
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

fn fetch_text(url: &str, max: u64, seconds: u64) -> Result<String, String> {
    String::from_utf8(fetch(url, None, max, seconds)?).map_err(|_| format!("{url}: not text"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("remoteman-viewer-updater-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn prefs_round_trip() {
        let dir = temp_dir("prefs");
        let defaults = load_prefs(&dir);
        assert_eq!(defaults, Prefs { look: true, auto: false, put_away: String::new() });
        let custom = Prefs { look: false, auto: true, put_away: "0.1.35".into() };
        save_prefs(&dir, &custom);
        assert_eq!(load_prefs(&dir), custom);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_detects_upgrade_and_failure() {
        let dir = temp_dir("pending");
        let log = dir.join("setup.log");
        std::fs::write(&log, "step: files\n  FAILED: file in use\n").unwrap();
        let pending = Pending { from: "0.1.33".into(), to: "0.1.34".into(), log: log.display().to_string() };
        assert_eq!(evaluate_pending(&pending, &Version::parse("0.1.34").unwrap()), Some(State::Updated(Version::parse("0.1.33").unwrap())));
        let failed = evaluate_pending(&pending, &Version::parse("0.1.33").unwrap()).unwrap();
        assert_eq!(failed, State::Failed("the update to 0.1.34 didn't install: file in use".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_json_matches_viewer_app_contract() {
        let this = Version::parse("0.1.33").unwrap();
        let release = Release::of(&WINDOWS_VIEWER, FILES, Version::parse("0.1.34").unwrap());
        let now = Now {
            state: State::Available(release.version.clone()),
            prefs: Prefs { look: true, auto: false, put_away: String::new() },
            newer: Some(release),
            asked: None,
            checked: Some(1_700_000_000),
            install_failed: false,
            after_session: false,
            stop: false,
        };
        let json = build_state_json(&this, &now, &Ok(PathBuf::from(r"C:\remoteman")), false);
        assert_eq!(json["mac"], false);
        assert_eq!(json["windows"], true);
        assert_eq!(json["version"], "0.1.33");
        assert_eq!(json["newer"], "0.1.34");
        assert_eq!(json["ready"], "");
        assert_eq!(json["can"], true);
        assert_eq!(json["mode"], "auto");
        assert_eq!(json["look"], true);
        assert_eq!(json["auto"], false);
        assert_eq!(json["sidebar_notice"], true);
        assert!(json["words"].as_str().unwrap().contains("0.1.34"));
    }
}
