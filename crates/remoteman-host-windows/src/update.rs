//! Updates, the part that needs no Windows: what is shared with the Linux host (where the newest
//! release is read from, how versions compare, the `.sha256` beside each file and its signature,
//! which downloads to delete: `remoteman_core::update`), the installer's name, and which of the
//! host's options an install of the new version can be given again. `updater.rs` does the rest:
//! asking, downloading, running the installer.

pub use remoteman_core::update::{FILES, Mode, PAGE, RELEASE_KEY, Release, State, Version, hash, sha256_of, signed};
use remoteman_core::update::WINDOWS_HOST;

/// What this host is called in the state said to its owner.
pub const MACHINE: &str = "PC";

/// The newest host installer that remoteman's download page links.
pub fn newest_on_page(html: &str) -> Result<Release, String> {
    remoteman_core::update::newest_on_page(html, FILES, &WINDOWS_HOST)
}

/// What the updates folder holds that can go (`remoteman_core::update::stale`).
pub fn stale(names: &[String], current: &Version, keep: Option<&str>) -> Vec<String> {
    remoteman_core::update::stale(names, &WINDOWS_HOST, current, keep)
}

/// What an install of the new version is given, so that its service starts the host as now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Carried {
    /// The installer's own options: `--encoder NAME`, `--no-pair`, `--refine-qp QP`,
    /// `--rate-buffer-fps N`.
    pub installer: Vec<String>,
    /// `--updates`, which the installer can't be given: kept with the host's settings instead.
    pub updates: Option<String>,
}

/// The host's options as the service started it (its own command line, `state` its state
/// folder), turned into what the installer takes. The installer writes the service's command
/// line anew from its own options (windows/host-installer/setup.ps1): it always writes `--state`
/// and `--log` (as `state` and `state\host.log`), `--ask` when Remoteman Host isn't installed and
/// there is no `--no-pair`, and the service adds `--stop-event`; it takes `--encoder`,
/// `--no-pair`, `--refine-qp` and `--rate-buffer-fps`, and nothing else. Any other option, with its values, would be lost by an update,
/// so they are the error.
pub fn carry(host_args: &[String], state: &str) -> Result<Carried, String> {
    let same = |a: &str, b: &str| a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'));
    let log = format!("{}\\host.log", state.trim_end_matches('\\'));
    let mut carried = Carried::default();
    let mut lost: Vec<String> = Vec::new();
    let mut args = host_args.iter().peekable();
    while let Some(arg) = args.next() {
        let mut value = || args.next_if(|v| !v.starts_with("--")).cloned();
        match arg.as_str() {
            "--state" => match value() {
                Some(v) if same(&v, state) => {}
                v => lost.push(format!("--state {}", v.unwrap_or_default())),
            },
            "--log" => match value() {
                Some(v) if same(&v, &log) => {}
                v => lost.push(format!("--log {}", v.unwrap_or_default())),
            },
            "--ask" => {}
            "--stop-event" => {
                value();
            }
            "--no-pair" => carried.installer.push("--no-pair".into()),
            "--encoder" | "--refine-qp" | "--rate-buffer-fps" => match value() {
                Some(v) => carried.installer.extend([arg.clone(), v]),
                None => lost.push(arg.clone()),
            },
            "--updates" => carried.updates = value(),
            other => {
                let mut said = vec![other.to_string()];
                while let Some(v) = args.next_if(|v| !v.starts_with("--")) {
                    said.push(v.clone());
                }
                lost.push(said.join(" "));
            }
        }
    }
    if lost.is_empty() {
        Ok(carried)
    } else {
        let them = if lost.len() == 1 { "it" } else { "them" };
        Err(format!(
            "the service starts the host with {}, which remoteman's installer can't be given (it takes --encoder, --no-pair, --refine-qp and --rate-buffer-fps only), so an update would lose {them}: install the update by hand, then put {them} back on the service's command line",
            lost.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    const STATE: &str = r"C:\ProgramData\remoteman\host";

    fn carried(line: &str) -> Result<Carried, String> {
        carry(&strings(&line.split(' ').collect::<Vec<_>>()), STATE)
    }

    #[test]
    fn the_installers_options_are_carried() {
        // As setup.ps1 writes the service's command line, and the service adds its event.
        let plain = carried(r"--state C:\ProgramData\remoteman\host --log C:\ProgramData\remoteman\host\host.log --stop-event Global\remoteman-host-stop").unwrap();
        assert_eq!(plain, Carried::default());
        let ask = carried(r"--state C:\ProgramData\remoteman\host --log C:\ProgramData\remoteman\host\host.log --ask").unwrap();
        assert!(ask.installer.is_empty());
        let both = carried(r"--state c:\programdata\remoteman\host\ --log C:\ProgramData\remoteman\host\host.log --encoder d3d12 --no-pair --updates install --stop-event E").unwrap();
        assert_eq!(both.installer, strings(&["--encoder", "d3d12", "--no-pair"]));
        assert_eq!(both.updates.as_deref(), Some("install"));
        let still = carried(r"--state C:\ProgramData\remoteman\host --refine-qp 20 --rate-buffer-fps 0 --stop-event E").unwrap();
        assert_eq!(still.installer, strings(&["--refine-qp", "20", "--rate-buffer-fps", "0"]));
    }

    #[test]
    fn options_the_installer_cant_take_stop_the_update() {
        let why = carried(r"--state C:\ProgramData\remoteman\host --encoder nvenc --refine no --d3d12-av1 --stop-event E").unwrap_err();
        assert!(why.contains("--refine no, --d3d12-av1"), "{why}");
        assert!(why.contains("lose them"), "{why}");
        let why = carried(r"--state D:\elsewhere --log C:\ProgramData\remoteman\host\host.log").unwrap_err();
        assert!(why.contains(r"--state D:\elsewhere") && why.contains("lose it"), "{why}");
        assert!(carried(r"--log C:\temp\host.log").is_err());
        assert!(carried("--allow files,clipboard").unwrap_err().contains("--allow files,clipboard"));
    }
}
