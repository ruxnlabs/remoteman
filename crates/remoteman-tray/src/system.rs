//! What Remoteman Host knows of this computer apart from the host: where it keeps its own two
//! choices (to open at sign-in, and to notify), the AppImage it runs from, and the whole-computer
//! install beside it, which it runs from whenever that isn't older than itself.


use std::io::Write;
/// Write a line to stdout without panicking when the reader is gone (e.g. launched from an
/// AppImage manager whose pipe closed).
pub fn say(args: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stdout(), "{args}");
}

/// The same for stderr.
pub fn say_err(args: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "{args}");
}

/// Where this program keeps its own two choices (the host's are the host's).
pub fn state_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    base.join("remoteman")
}

/// The entry that opens this program, icon only, when its owner signs in.
pub fn autostart() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("autostart/dev.remoteman.Host.desktop")
}

/// The AppImage this program was started from, if it was.
pub fn appimage() -> Option<std::path::PathBuf> {
    std::env::var_os("APPIMAGE").map(std::path::PathBuf::from)
}

/// Where the whole-computer install keeps its programs (scripts/install-daemon.sh).
pub const INSTALLED: &str = "/usr/local/lib/remoteman";

/// Whether the whole-computer host is installed.
pub fn installed() -> bool {
    std::path::Path::new("/etc/systemd/user/remoteman-agent.service").exists()
}

/// How to move from SDDM to Plasma Login (as scripts/install-daemon.sh says it too).
pub const SWITCH_TO_PLASMA_LOGIN: &str = "To switch to Plasma Login, install it (on Arch, the package plasma-login-manager), then run sudo systemctl disable sddm and sudo systemctl enable plasmalogin, and restart the computer.";

/// What this computer's login manager is, when the whole-computer host can't work with it: it
/// needs GDM or Plasma Login (scripts/install-daemon.sh), and anything else (SDDM, say) is said.
pub fn unsupported_login_manager() -> Option<String> {
    let name = match std::fs::read_link("/etc/systemd/system/display-manager.service") {
        Ok(target) => target.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        Err(_) => String::new(),
    };
    match name.as_str() {
        "gdm" | "plasmalogin" => None,
        "" => Some("this computer has none that systemd starts.".to_owned()),
        // KDE's own login screen replaces SDDM: how to switch is said too.
        "sddm" => Some(format!("this computer's is SDDM. {SWITCH_TO_PLASMA_LOGIN}")),
        "lightdm" => Some("this computer's is LightDM.".to_owned()),
        _ => Some(format!("this computer's is {name}.")),
    }
}

/// Which version the whole-computer host is: the `version` file the install leaves beside its
/// programs (scripts/install-daemon.sh, from the AppImage). `None`: an install from before
/// there was one, so older than this app, or one made from a build of the source.
pub fn installed_version() -> Option<String> {
    std::fs::read_to_string(std::path::Path::new(INSTALLED).join("version")).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Whether version `a` comes before version `b`: numbers between dots, compared as numbers
/// (0.1.9 before 0.1.10), a missing one as 0. A version that isn't such numbers comes first.
pub fn version_before(a: &str, b: &str) -> bool {
    let parse = |v: &str| v.split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<u64>>>();
    match (parse(a), parse(b)) {
        (Some(a), Some(b)) => {
            let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
            (0..a.len().max(b.len())).map(|i| at(&a, i).cmp(&at(&b, i))).find(|o| o.is_ne()) == Some(std::cmp::Ordering::Less)
        }
        (None, Some(_)) => true,
        _ => false,
    }
}

/// Whether the whole-computer host is older than this app, so that installing it again from
/// this AppImage brings it up to date. Never when it is the same version or a newer one: this
/// AppImage would put an older host in its place. (Replacing the AppImage doesn't change what
/// was copied to the system; nothing but installing again does.)
pub fn installed_older() -> bool {
    installed() && installed_version().is_none_or(|v| version_before(&v, env!("CARGO_PKG_VERSION")))
}

/// The AppImage the whole-computer install keeps beside its programs (scripts/install-daemon.sh),
/// which the daemon's updates replace with the new one.
pub fn installed_appimage() -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(INSTALLED).join("remoteman-host.AppImage");
    (installed() && path.is_file()).then_some(path)
}

/// The AppImage this program should run from instead of the one it was opened from: the
/// whole-computer install's, unless that is older than this program (then this one offers to
/// update the install instead). Run from that copy already, only once an update has replaced it.
pub fn better_appimage() -> Option<std::path::PathBuf> {
    let own = appimage()?;
    let theirs = installed_appimage()?;
    let version = installed_version()?;
    let this = env!("CARGO_PKG_VERSION");
    if version_before(&version, this) {
        return None;
    }
    let same = own.canonicalize().ok() == theirs.canonicalize().ok();
    (!same || version_before(this, &version)).then_some(theirs)
}

/// Start `appimage` in this program's place, as if opened anew: without what this AppImage put
/// into the environment for itself (its folders, and its libraries where the computer lacks
/// them), and without its open files. The AppImage runtime hands this program a pipe and a
/// handle on its mount's folder, and keeps the mount up while they are open anywhere: passed on,
/// the old AppImage would stay mounted for as long as the new one runs.
pub fn command_for(appimage: &std::path::Path) -> std::process::Command {
    let fds: Vec<i32> = std::fs::read_dir("/proc/self/fd").map(|dir| dir.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|&fd| fd > 2).collect()).unwrap_or_default();
    for fd in fds {
        // SAFETY: only the flag that closes it in a program started from here is set; a number
        // that was the listing's own (closed by now) is refused, which is fine.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let mut command = std::process::Command::new(appimage);
    let ours = |part: &str| std::env::var("APPDIR").is_ok_and(|dir| !dir.is_empty() && part.starts_with(&dir)) || part.contains("/remoteman-libs-");
    for name in ["LD_LIBRARY_PATH", "GSETTINGS_SCHEMA_DIR", "XDG_DATA_DIRS"] {
        if let Ok(value) = std::env::var(name) {
            let kept: Vec<&str> = value.split(':').filter(|p| !p.is_empty() && !ours(p)).collect();
            if kept.is_empty() { command.env_remove(name) } else { command.env(name, kept.join(":")) };
        }
    }
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "REMOTEMAN_TRAY_AFTER"] {
        command.env_remove(name);
    }
    command
}

/// Started by a program that moved here (`REMOTEMAN_TRAY_AFTER`, its process): only one of this
/// program runs at a time, so wait for it to have gone (a few seconds at most).
pub fn wait_for_the_one_before() {
    let Some(pid) = std::env::var("REMOTEMAN_TRAY_AFTER").ok().and_then(|p| p.parse::<u32>().ok()) else { return };
    // SAFETY: the variable is read once, here, before any thread starts.
    unsafe { std::env::remove_var("REMOTEMAN_TRAY_AFTER") };
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while proc.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A host's words as a sentence: a capital first, a full stop last.
pub fn sentence(words: &str) -> String {
    let mut chars = words.trim().chars();
    let mut out: String = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    out.push_str(chars.as_str());
    if !out.is_empty() && !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

pub fn set_autostart(on: bool) -> std::io::Result<()> {
    let path = autostart();
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    // Run from an AppImage, this program's own file is inside a mount that is gone at the
    // next sign-in: the AppImage is what to start, the whole-computer install's where that is
    // the one to run from (its updates keep it up to date).
    let program = match appimage() {
        Some(appimage) => better_appimage().unwrap_or(appimage),
        None => std::env::current_exe()?,
    };
    std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new("/")))?;
    std::fs::write(path, format!("[Desktop Entry]\nType=Application\nName=Remoteman Host\nComment=The icon in the top bar for this computer's sharing\nExec=\"{}\" --background\nIcon=dev.remoteman.Host\nX-GNOME-Autostart-enabled=true\n", program.display()))
}

/// The window's look, as chosen on its About page: which of `remoteman_ui::theme`'s themes,
/// backdrops and accents. Kept by this app, not the host: it is this window's alone.
pub fn look() -> [usize; 3] {
    use remoteman_ui::theme::{LOOK_ACCENTS, LOOK_BACKDROPS, LOOK_THEMES};
    let text = std::fs::read_to_string(state_dir().join("host-look")).unwrap_or_default();
    let at = |key: &str, list: &[(&str, &str)]| {
        let value = text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v));
        list.iter().position(|(k, _)| Some(*k) == value).unwrap_or(0)
    };
    [at("theme", &LOOK_THEMES), at("backdrop", &LOOK_BACKDROPS), at("accent", &LOOK_ACCENTS)]
}

pub fn set_look(look: [usize; 3]) -> std::io::Result<()> {
    use remoteman_ui::theme::{LOOK_ACCENTS, LOOK_BACKDROPS, LOOK_THEMES};
    std::fs::create_dir_all(state_dir())?;
    std::fs::write(state_dir().join("host-look"), format!("theme={}\nbackdrop={}\naccent={}\n", LOOK_THEMES[look[0].min(2)].0, LOOK_BACKDROPS[look[1].min(2)].0, LOOK_ACCENTS[look[2].min(2)].0))
}

/// Whether its owner wants to be told when a device connects. Off until asked for.
pub fn notifies() -> bool {
    state_dir().join("tray-notify").exists()
}

pub fn set_notifies(on: bool) -> std::io::Result<()> {
    let path = state_dir().join("tray-notify");
    if on {
        std::fs::create_dir_all(state_dir())?;
        std::fs::write(path, "on\n")
    } else {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// The graphics card choices, as the host takes them and as they are shown.
pub const GRAPHICS: [(&str, &str); 2] = [("discrete", "Discrete"), ("integrated", "Integrated")];
pub const GRAPHICS_SAID: &str = "The card that encodes the picture. Discrete is faster; integrated saves battery. A change applies when sharing next starts.";

/// What gets a paired device in while this computer is locked: as the host says it, and as
/// the window does.
pub const UNLOCKS: [(&str, &str); 3] = [("off", "Can't get in"), ("password", "Gets in with my password"), ("key", "Gets in without a password")];

/// This computer's name.
pub fn computer_name() -> String {
    std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_owned()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "this computer".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_older_host_is_offered_as_an_update() {
        assert!(version_before("0.1.6", "0.1.15"));
        assert!(version_before("0.1.15", "0.2"));
        assert!(version_before("0.9.99", "1.0.0"));
        // The same version, or a newer one: installing from this AppImage would go back.
        assert!(!version_before("0.1.15", "0.1.15"));
        assert!(!version_before("0.2", "0.2.0"));
        assert!(!version_before("0.1.15", "0.1.6"));
        assert!(!version_before("0.2.0", "0.1.99"));
        // What isn't a version is older than one, and nothing is older than it.
        assert!(version_before("", "0.1.15"));
        assert!(version_before("0.1.x", "0.1.15"));
        assert!(!version_before("0.1.15", "garbage"));
    }

    #[test]
    fn the_two_choices_are_kept_and_taken_back() {
        let dir = std::env::temp_dir().join(format!("remoteman-tray-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // SAFETY: the only test that reads or sets these.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
            std::env::set_var("XDG_STATE_HOME", dir.join("state"));
        }
        assert!(!autostart().exists() && !notifies());
        set_autostart(true).unwrap();
        let entry = std::fs::read_to_string(autostart()).unwrap();
        assert!(autostart().starts_with(dir.join("config/autostart")));
        assert!(entry.contains("--background") && entry.contains("Type=Application"), "{entry}");
        set_autostart(false).unwrap();
        set_autostart(false).unwrap();
        assert!(!autostart().exists());
        set_notifies(true).unwrap();
        assert!(notifies());
        set_notifies(false).unwrap();
        set_notifies(false).unwrap();
        assert!(!notifies());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
