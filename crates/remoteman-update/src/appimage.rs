//! An AppImage that updates itself: Remoteman Host and the viewer, opened from an AppImage the
//! user keeps (in Downloads, say). The whole-computer host's daemon updates its own copy
//! (crates/remoteman-daemon/src/updater.rs); this is everything else.
//!
//! It looks on remoteman's download page for a newer AppImage of its kind a minute after the
//! program starts and every 12 hours after that, and when asked. With updates installed by
//! themselves (the default) it downloads the newer one next to the AppImage, checks it against
//! the SHA-256 published beside it (and, once releases are signed, the signature over that), and
//! puts it in the AppImage's place with a rename, so the file's path stays as it was: launchers,
//! the host's user service and the entry that opens it at sign-in all name the path, and from
//! then on start the new version. What runs now goes on from the old one, which the kernel keeps
//! until it ends; the program says the new one is ready and can restart into it
//! ([`Updater::restart_command`]).
//!
//! Where it can't (not opened from an AppImage, the whole-computer host's copy, or a folder the
//! user can't write to), it says why, and only looks.
//!
//! For tests: `REMOTEMAN_UPDATE_PAGE`, `REMOTEMAN_UPDATE_FILES` and `REMOTEMAN_UPDATE_KEY` (see
//! fetch.rs), and `REMOTEMAN_UPDATE_FIRST`, the seconds before the first look.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::fetch::{Source, fetch, fetch_text};
use crate::{Kind, Mode, Release, State, Version};

const FIRST: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(12 * 3600);
/// After a look that failed (no network, say).
const AGAIN: Duration = Duration::from_secs(3600);

/// The whole-computer host's folder: its copy is updated by its daemon.
const WHOLE_COMPUTER: &str = "/usr/local/lib/remoteman";

/// How updates stand, for the program to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub this: Version,
    pub state: State,
    pub mode: Mode,
    /// A newer release seen and not yet put in place.
    pub newer: Option<Version>,
    /// The version put in the AppImage's place, which runs from the next start.
    pub ready: Option<Version>,
    /// The AppImage it updates, or why it can't update one.
    pub appimage: Result<PathBuf, String>,
}

impl Status {
    /// Whether an update can be put in place here.
    pub fn can_install(&self) -> bool {
        self.appimage.is_ok()
    }

    /// The state as a sentence, for a program of version `this`.
    pub fn words(&self) -> String {
        self.state.words(&self.this, "app")
    }

    /// Busy: a look or a download is under way.
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Checking | State::Downloading(_))
    }
}

struct Now {
    state: State,
    mode: Mode,
    newer: Option<Release>,
    ready: Option<Version>,
    asked: Option<Asked>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Check,
    Install,
}

struct Inner {
    kind: Kind,
    now: Mutex<Now>,
    wake: Condvar,
    source: Source,
    appimage: Result<PathBuf, String>,
    /// Where the owner's choice is kept.
    saved: PathBuf,
    changed: Box<dyn Fn() + Send + Sync>,
}

/// The updates of one program. Cheap to clone.
#[derive(Clone)]
pub struct Updater(Arc<Inner>);

impl Updater {
    /// Start looking for updates of `kind` on a thread of its own. The owner's choice is kept in
    /// `settings` (a folder of the program's own); `changed` is called (on that thread, with
    /// nothing held) whenever the status changes.
    pub fn start(kind: Kind, settings: &Path, changed: impl Fn() + Send + Sync + 'static) -> Updater {
        let saved = settings.join("updates");
        let mode = std::fs::read_to_string(&saved).ok().and_then(|w| Mode::parse(w.trim())).unwrap_or(Mode::Install);
        let inner = Arc::new(Inner {
            kind,
            now: Mutex::new(Now { state: State::NotYet, mode, newer: None, ready: None, asked: None }),
            wake: Condvar::new(),
            source: Source::from_env(),
            appimage: appimage(),
            saved,
            changed: Box::new(changed),
        });
        let watching = inner.clone();
        if let Err(e) = std::thread::Builder::new().name("updates".into()).spawn(move || watch(&watching)) {
            inner.set(State::Failed(format!("couldn't start looking for updates ({e})")));
        }
        Updater(inner)
    }

    pub fn status(&self) -> Status {
        let now = self.0.now.lock().unwrap();
        Status {
            this: Version::this(),
            state: now.state.clone(),
            mode: now.mode,
            newer: now.newer.as_ref().map(|r| r.version.clone()),
            ready: now.ready.clone(),
            appimage: self.0.appimage.clone(),
        }
    }

    /// Look now.
    pub fn check(&self) {
        self.ask(Asked::Check);
    }

    /// Download the newer one and put it in place now (looking first if need be).
    pub fn install(&self) {
        self.ask(Asked::Install);
    }

    /// Whether to install updates by themselves (`Install`) or only say there is one (`Check`),
    /// from now on and at later starts.
    pub fn set_mode(&self, mode: Mode) -> Result<(), String> {
        if let Some(dir) = self.0.saved.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&self.0.saved, mode.as_str()).map_err(|e| format!("{}: {e}", self.0.saved.display()))?;
        self.0.now.lock().unwrap().mode = mode;
        if mode == Mode::Install {
            // A newer one already seen goes in now.
            self.ask(Asked::Install);
        }
        (self.0.changed)();
        Ok(())
    }

    /// The command that starts the AppImage (the new version, once one is ready), as from the
    /// desktop: without what this AppImage's start put in the environment.
    pub fn restart_command(&self) -> Option<Command> {
        self.0.appimage.as_ref().ok().map(|path| clean_command(path))
    }

    fn ask(&self, asked: Asked) {
        let mut now = self.0.now.lock().unwrap();
        // An install asked for outranks a look.
        if now.asked != Some(Asked::Install) {
            now.asked = Some(asked);
        }
        self.0.wake.notify_all();
    }
}

/// A command that starts `appimage` as the desktop would: without the variables an AppImage's
/// start sets (`APPDIR`, `APPIMAGE` and the rest), and without the paths into its own mount.
pub fn clean_command(appimage: &Path) -> Command {
    let mut command = Command::new(appimage);
    let ours = |part: &str| std::env::var("APPDIR").is_ok_and(|dir| !dir.is_empty() && part.starts_with(&dir)) || part.contains("/remoteman-libs-");
    for name in ["LD_LIBRARY_PATH", "GSETTINGS_SCHEMA_DIR", "XDG_DATA_DIRS"] {
        if let Ok(value) = std::env::var(name) {
            let kept: Vec<&str> = value.split(':').filter(|p| !p.is_empty() && !ours(p)).collect();
            if kept.is_empty() {
                command.env_remove(name)
            } else {
                command.env(name, kept.join(":"))
            };
        }
    }
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(name);
    }
    command
}

/// The AppImage this program was opened from, if it may replace it.
fn appimage() -> Result<PathBuf, String> {
    let Some(said) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) else {
        return Err("this copy wasn't opened from an AppImage, so it doesn't update itself".into());
    };
    let path = std::fs::canonicalize(&said).map_err(|e| format!("its AppImage, {}, can't be found ({e})", Path::new(&said).display()))?;
    if path.starts_with(WHOLE_COMPUTER) {
        return Err("this is the whole-computer host's copy, which the host updates".into());
    }
    let dir = path.parent().ok_or("its AppImage has no folder")?;
    let writable = |p: &Path| CString::new(p.as_os_str().as_bytes()).is_ok_and(|c| {
        // SAFETY: a plain query with a string this function owns.
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    });
    if !writable(dir) || !writable(&path) {
        return Err(format!("you can't write to {}, so updates have to be downloaded from remoteman.ruxn.com by hand", dir.display()));
    }
    Ok(path)
}

impl Inner {
    fn set(&self, state: State) {
        let changed = {
            let mut now = self.now.lock().unwrap();
            let changed = now.state != state;
            now.state = state;
            changed
        };
        if changed {
            (self.changed)();
        }
    }

    /// Look at the download page. Whether it could be read.
    fn check(&self) -> bool {
        self.set(State::Checking);
        let found = fetch_text(&self.source, &self.source.page, 2 << 20, 30).and_then(|html| crate::newest_on_page(&html, &self.source.files, &self.kind));
        match found {
            Ok(release) => {
                let ready = self.now.lock().unwrap().ready.clone();
                let installed = ready.unwrap_or_else(Version::this);
                if release.version > installed {
                    let version = release.version.clone();
                    self.now.lock().unwrap().newer = Some(release);
                    self.set(State::Available(version));
                } else {
                    let mut now = self.now.lock().unwrap();
                    now.newer = None;
                    let state = match &now.ready {
                        Some(v) => State::Ready(v.clone()),
                        None => State::UpToDate(release.version),
                    };
                    drop(now);
                    self.set(state);
                }
                true
            }
            Err(why) => {
                self.set(State::Failed(format!("couldn't look for updates: {why}")));
                false
            }
        }
    }

    /// Download `release` next to the AppImage, check it, and put it in the AppImage's place.
    fn install(&self, release: &Release) -> Result<(), String> {
        let path = self.appimage.clone()?;
        let dir = path.parent().ok_or("its AppImage has no folder")?;
        self.set(State::Downloading(release.version.clone()));
        let sums = fetch_text(&self.source, &release.sha256_url(), 4096, 30)?;
        if !self.source.key.is_empty() {
            let signature = fetch_text(&self.source, &release.signature_url(), 4096, 30)?;
            crate::signed(&sums, &signature, &self.source.key, &release.file)?;
        }
        let want = crate::sha256_of(&sums, &release.file)?;
        // Hidden, unique temp file beside the AppImage (same filesystem, O_CREAT | O_EXCL to
        // prevent symlink/TOCTOU attacks in shared directories).
        let unique = format!(
            ".{}.{}.{}.part",
            release.file,
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        );
        let part = dir.join(unique);
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true).mode(0o600);
            opts.open(&part).map_err(|e| format!("{}: {e}", part.display()))?;
        }
        let gone = |why: String| {
            let _ = std::fs::remove_file(&part);
            why
        };
        fetch(&self.source, &release.url, Some(&part), 1 << 30, 30 * 60).map_err(gone)?;
        let got = crate::hash(&part).map_err(gone)?;
        if got != want {
            return Err(gone(format!("{} doesn't match the SHA-256 published beside it ({got}, not {want}): deleted, not used", release.file)));
        }
        let mode = (std::fs::metadata(&path).map(|m| m.permissions().mode()).unwrap_or(0o755) & 0o755) | 0o500;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(mode)).map_err(|e| gone(format!("{}: {e}", part.display())))?;
        std::fs::File::open(&part).and_then(|f| f.sync_all()).map_err(|e| gone(format!("{}: {e}", part.display())))?;
        std::fs::rename(&part, &path).map_err(|e| gone(format!("{} couldn't be replaced: {e}", path.display())))?;
        {
            let mut now = self.now.lock().unwrap();
            now.ready = Some(release.version.clone());
            now.newer = None;
        }
        self.set(State::Ready(release.version.clone()));
        Ok(())
    }
}

fn watch(s: &Inner) {
    let first = std::env::var("REMOTEMAN_UPDATE_FIRST").ok().and_then(|v| v.parse().ok()).map_or(FIRST, Duration::from_secs);
    let mut next = Instant::now() + first;
    loop {
        let asked = {
            let mut now = s.now.lock().unwrap();
            loop {
                if let Some(asked) = now.asked.take() {
                    break Some(asked);
                }
                let left = next.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break None;
                }
                now = s.wake.wait_timeout(now, left).unwrap().0;
            }
        };
        let mode = s.now.lock().unwrap().mode;
        if asked.is_some() || mode != Mode::Off {
            let fresh = s.now.lock().unwrap().newer.is_some() && asked == Some(Asked::Install);
            // An install asked for right after a look goes by that look.
            if !fresh {
                next = Instant::now() + if s.check() { EVERY } else { AGAIN };
            }
        } else {
            next = Instant::now() + EVERY;
        }
        let Some(release) = s.now.lock().unwrap().newer.clone() else { continue };
        if asked != Some(Asked::Install) && mode != Mode::Install {
            continue;
        }
        if s.appimage.is_err() {
            continue;
        }
        if let Err(why) = s.install(&release) {
            s.set(State::Failed(why));
        }
    }
}
