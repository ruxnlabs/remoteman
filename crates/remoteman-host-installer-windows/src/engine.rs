//! The steps of installing and of uninstalling, run on a thread of their own (the pages hear
//! of each through events) or, silently, on the main one. The host's system steps are
//! setup.ps1's (windows/host-installer/setup.ps1): this only stops what is running, puts the
//! files in place, runs setup.ps1, and keeps Settings > Apps and the start at sign-in in order.
//! The viewer's are fewer: what runs from its folder closed, the files, its Settings > Apps
//! entry and its Start menu shortcut, all its user's own.
//!
//! Every change to the system goes through `Ctx::dry_run`: in a dry run it is written to the
//! log as what would be done, and the files go into a folder in %TEMP% instead of Program Files.
//! What is only read (is the service running, is there an earlier install) is read for real.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::archive::{self, Archive};
use crate::system::{self, ServiceState};
use crate::{Product, log, product};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Install,
    Uninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepId {
    // Installing.
    Stop,
    Files,
    Register,
    Setup,
    Steam,
    App,
    // Uninstalling.
    CloseApp,
    Unsetup,
    Delete,
    Entries,
}

impl StepId {
    /// Its name for `--fail-at`.
    pub fn key(self) -> &'static str {
        match self {
            StepId::Stop | StepId::CloseApp => "stop",
            StepId::Files | StepId::Delete => "files",
            StepId::Register => "register",
            StepId::Setup | StepId::Unsetup => "setup",
            StepId::App => "app",
            StepId::Steam => "steam",
            StepId::Entries => "entries",
        }
    }
}

/// How this run goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Ctx {
    pub mode: Mode,
    pub dry_run: bool,
    /// A step that fails on purpose (dry runs only).
    pub fail_at: Option<String>,
    /// The setup file the files to install are read from.
    pub source: PathBuf,
    /// `C:\Program Files\remoteman host` (the viewer's: `%LOCALAPPDATA%\Programs\remoteman`).
    pub real_dir: PathBuf,
    /// Where the files go: `real_dir`, or in a dry run a folder in %TEMP%.
    pub dir: PathBuf,
    /// Install Steam's sound devices from the owner's Steam folder, if Steam is there and they
    /// aren't (the checkbox on the first page).
    pub install_steam: bool,
    /// The service's options (`--trust`, `--encoder`, `--no-pair`, `--refine-qp`,
    /// `--rate-buffer-fps`), for setup.ps1 install.
    pub service: ServiceOptions,
}

/// What the service is set up with, beside its defaults (src/main.rs says what each does).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServiceOptions {
    pub trust: Option<PathBuf>,
    pub encoder: Option<String>,
    pub no_pair: bool,
    pub refine_qp: Option<String>,
    pub rate_buffer_fps: Option<String>,
}

impl ServiceOptions {
    /// setup.ps1's parameters for them.
    pub fn setup_args(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(trust) = &self.trust {
            out.extend(["-Trust".to_string(), trust.to_string_lossy().into_owned()]);
        }
        if let Some(encoder) = &self.encoder {
            out.extend(["-Encoder".to_string(), encoder.clone()]);
        }
        if self.no_pair {
            out.push("-NoPair".into());
        }
        if let Some(qp) = &self.refine_qp {
            out.extend(["-RefineQp".to_string(), qp.clone()]);
        }
        if let Some(n) = &self.rate_buffer_fps {
            out.extend(["-RateBufferFps".to_string(), n.clone()]);
        }
        out
    }
}

impl Ctx {
    pub fn new(args: &crate::Args, source: PathBuf) -> Ctx {
        let real_dir = system::install_dir();
        let dir = if args.dry_run { dry_run_dir() } else { real_dir.clone() };
        Ctx {
            mode: if args.uninstall { Mode::Uninstall } else { Mode::Install },
            dry_run: args.dry_run,
            fail_at: if args.dry_run { args.fail_at.clone() } else { None },
            source,
            real_dir,
            dir,
            install_steam: false,
            service: ServiceOptions {
                trust: args.trust.clone(),
                encoder: args.encoder.clone(),
                no_pair: args.no_pair,
                refine_qp: args.refine_qp.clone(),
                rate_buffer_fps: args.rate_buffer_fps.clone(),
            },
        }
    }

    fn real(&self, path: &Path) -> String {
        path.display().to_string()
    }
}

/// Where a dry run puts the files.
pub fn dry_run_dir() -> PathBuf {
    std::env::temp_dir().join(format!("{}-dry-run", product().setup_name())).join(product().name())
}

/// The program the product starts the user with, under an install folder: the host's app
/// (Remoteman Host), or the viewer itself.
pub fn app_exe(dir: &Path) -> PathBuf {
    match product() {
        Product::Host => dir.join(r"app\remoteman-host-app.exe"),
        Product::Viewer => dir.join("remoteman.exe"),
    }
}

/// The product's shortcut in Start: the host's for everyone, the viewer's for its user.
fn shortcut() -> Option<PathBuf> {
    match product() {
        Product::Host => system::common_programs().map(|p| p.join(system::SHORTCUT)),
        Product::Viewer => system::user_programs().map(|p| p.join(system::VIEWER_SHORTCUT)),
    }
}

/// What is there before anything is done.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    /// The version this setup installs.
    pub version: String,
    /// The files to install have Remoteman Host.
    pub has_app: bool,
    pub installed: Option<Installed>,
    /// Remoteman Host is installed now.
    pub app_installed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub version: String,
    /// Installed by the Inno Setup installer.
    pub inno: bool,
}

pub fn facts(ctx: &Ctx, archive: Option<&Archive>) -> Facts {
    let host = product() == Product::Host;
    let ours = system::open_key(&system::uninstall_key(), system::VIEW64).map(|k| k.get_str("DisplayVersion").unwrap_or_default());
    let inno = [system::VIEW64, system::VIEW32].into_iter().filter(|_| host).find_map(|view| system::open_key(system::INNO_KEY, view)).map(|k| k.get_str("DisplayVersion").unwrap_or_default());
    // Files there with no entry (an entry deleted by hand, an install stopped half way).
    let left = ctx.real_dir.join(if host { "setup.ps1" } else { "remoteman.exe" }).exists();
    let installed = match (ours, inno) {
        (Some(v), _) => Some(Installed { version: v, inno: false }),
        (None, Some(v)) => Some(Installed { version: v, inno: true }),
        (None, None) if left => Some(Installed { version: String::new(), inno: false }),
        _ => None,
    };
    Facts {
        version: archive.map(|a| a.index.version.clone()).unwrap_or_default(),
        has_app: host && archive.is_some_and(|a| a.has_app()),
        installed,
        app_installed: host && app_exe(&ctx.real_dir).exists(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StepInfo {
    pub id: StepId,
    pub title: String,
    pub caption: String,
}

pub fn plan(ctx: &Ctx, facts: &Facts) -> Vec<StepInfo> {
    let step = |id, title: &str, caption: &str| StepInfo { id, title: title.into(), caption: caption.into() };
    let dir = ctx.real(&ctx.real_dir);
    if product() == Product::Viewer {
        return match ctx.mode {
            Mode::Install => vec![
                step(StepId::Stop, "remoteman", "Closed first, if it is open, so that its files can be replaced"),
                step(StepId::Register, "Settings > Apps", "An entry to remove it again, for you: first, so that whatever happens next can be undone"),
                step(StepId::Files, "Files", &format!("Into {dir}")),
                step(StepId::App, "Start", "A shortcut, remoteman, in your Start menu"),
            ],
            Mode::Uninstall => vec![
                step(StepId::CloseApp, "remoteman", "Closed, if it is open"),
                step(StepId::Delete, "Files", &format!("{dir}, deleted")),
                step(StepId::Entries, "Settings > Apps", "The entry and the shortcut in Start, removed"),
            ],
        };
    }
    match ctx.mode {
        Mode::Install => {
            let mut steps = vec![
                step(StepId::Stop, "The running host", if facts.app_installed { "Stopped first, with Remoteman Host, so that their files can be replaced" } else { "Stopped first, so that its files can be replaced" }),
                step(
                    StepId::Register,
                    "Settings > Apps",
                    if facts.installed.as_ref().is_some_and(|i| i.inno) {
                        "An entry to remove it again, in place of the earlier installer's: first, so that whatever happens next can be undone"
                    } else {
                        "An entry to remove it again: first, so that whatever happens next can be undone"
                    },
                ),
                step(StepId::Files, "Files", &format!("Into {dir}")),
                step(StepId::Setup, "Driver, firewall and service", "setup.ps1 installs remoteman's display driver, lets in UDP port 7791, and starts the service"),
                step(StepId::Steam, "Steam's sound devices", "Looks for Steam's Streaming Microphone and Streaming Speakers, which a device's microphone and a quiet PC speaker need; if Steam is here without them and you chose it, they are installed from your Steam folder"),
            ];
            if facts.has_app {
                steps.push(step(StepId::App, "Remoteman Host at sign-in", "Started for everyone who signs in to this PC, with a shortcut in Start"));
            } else if facts.app_installed {
                steps.push(step(StepId::App, "Remoteman Host", "The earlier one, and its start at sign-in, taken away"));
            }
            steps
        }
        Mode::Uninstall => vec![
            step(StepId::CloseApp, "Remoteman Host", "Closed, if it is open"),
            step(StepId::Unsetup, "Service, driver and firewall", "setup.ps1 removes the service, the display driver and what was trusted for it, the firewall rule, and this PC's key and paired devices"),
            step(StepId::Delete, "Files", &format!("{dir}, deleted")),
            step(StepId::Entries, "Settings > Apps", "The entry, the start at sign-in and the shortcut in Start, removed"),
        ],
    }
}

/// What the pages hear.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Started(StepId),
    /// A line about the step while it runs (setup.ps1's latest, the file being written).
    Detail(StepId, String),
    /// Done: a word for it ("Installed") and a line about it.
    Done(StepId, String, Option<String>),
    Failed(StepId, String),
    Finished(Outcome),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub failed: Option<(StepId, String)>,
    /// The log a failure points at.
    pub log: PathBuf,
    /// Files that go when Windows restarts.
    pub at_restart: usize,
}

struct Run<'a> {
    ctx: &'a Ctx,
    facts: &'a Facts,
    emit: &'a mut dyn FnMut(Event),
    at_restart: usize,
    /// This run writes to setup.log in the install folder too.
    setup_log: bool,
}

type StepResult = Result<(String, Option<String>), String>;

/// Runs every step of `plan`, stopping at the first that fails.
pub fn run(ctx: &Ctx, facts: &Facts, emit: &mut dyn FnMut(Event)) -> Outcome {
    let steps = plan(ctx, facts);
    log::say(&format!(
        "{} {} {}{} ({})",
        if ctx.mode == Mode::Install { "installing" } else { "uninstalling" },
        product().name(),
        facts.version,
        if ctx.dry_run { ", DRY RUN: nothing is changed" } else { "" },
        ctx.dir.display()
    ));
    if !ctx.dry_run && product().per_machine() {
        system::enable_debug_privilege();
    }
    let mut run = Run { ctx, facts, emit, at_restart: 0, setup_log: false };
    if ctx.mode == Mode::Uninstall && ctx.dir.exists() {
        log::also(Some(ctx.dir.join("setup.log")));
        run.setup_log = true;
    }
    let mut failed = None;
    for step in &steps {
        (run.emit)(Event::Started(step.id));
        log::say(&format!("step: {} ({})", step.title, step.id.key()));
        let started = Instant::now();
        let result = if ctx.fail_at.as_deref() == Some(step.id.key()) && step.id != StepId::Setup && step.id != StepId::Unsetup {
            std::thread::sleep(Duration::from_millis(600));
            Err(format!("this step was made to fail (--fail-at {})", step.id.key()))
        } else {
            run.step(step.id)
        };
        // A dry run's steps are quick; each is given a moment, so that the pages can be seen
        // walking through them.
        if ctx.dry_run && started.elapsed() < Duration::from_millis(900) {
            std::thread::sleep(Duration::from_millis(900) - started.elapsed());
        }
        match result {
            Ok((word, detail)) => {
                log::say(&format!("  {word}{} ({:.1} s)", detail.as_deref().map(|d| format!(": {d}")).unwrap_or_default(), started.elapsed().as_secs_f64()));
                (run.emit)(Event::Done(step.id, word, detail));
            }
            Err(reason) => {
                log::say(&format!("  FAILED: {reason}"));
                (run.emit)(Event::Failed(step.id, reason.clone()));
                failed = Some((step.id, reason));
                break;
            }
        }
    }
    let setup_log = ctx.dir.join("setup.log");
    let outcome = Outcome {
        ok: failed.is_none(),
        failed,
        log: if run.setup_log && setup_log.exists() { setup_log } else { log::path() },
        at_restart: run.at_restart,
    };
    log::say(if outcome.ok { "finished" } else { "stopped at the failure" });
    log::also(None);
    (run.emit)(Event::Finished(outcome.clone()));
    outcome
}

impl Run<'_> {
    fn step(&mut self, id: StepId) -> StepResult {
        match id {
            StepId::Stop => self.stop(),
            StepId::Files => self.files(),
            StepId::Register => self.register(),
            StepId::Setup => self.setup("install", id),
            StepId::App => self.app(),
            StepId::Steam => self.steam(),
            StepId::CloseApp => self.close_app(),
            StepId::Unsetup => self.setup("uninstall", id),
            StepId::Delete => self.delete(),
            StepId::Entries => self.entries(),
        }
    }

    fn would(&self, what: &str) {
        log::say(&format!("  would {what}"));
    }

    fn detail(&mut self, id: StepId, line: impl Into<String>) {
        (self.emit)(Event::Detail(id, line.into()));
    }

    /// Ends the processes running `exe`; how many there were.
    fn end(&mut self, exe: &Path) -> Result<usize, String> {
        let pids = system::processes_of(exe);
        for &pid in &pids {
            if self.ctx.dry_run {
                self.would(&format!("end {} (pid {pid})", exe.display()));
            } else {
                system::end_process(pid).map_err(|e| format!("{} (pid {pid}) couldn't be stopped: {e}", exe.display()))?;
                log::say(&format!("  ended {} (pid {pid})", exe.display()));
            }
        }
        Ok(pids.len())
    }

    // ---- Installing ----

    /// The host stopped before its files are replaced: the service, an older install's logon
    /// task, then any remoteman-host.exe left from the install folder, by its pid (as the Inno
    /// installer's PrepareToInstall did), and Remoteman Host, which holds its runtime's files.
    fn stop(&mut self) -> StepResult {
        let dir = &self.ctx.real_dir;
        if product() == Product::Viewer {
            let n = self.end(&app_exe(dir))?;
            return Ok(if n > 0 { ("Closed".into(), None) } else { ("Not open".into(), None) });
        }
        let mut stopped = Vec::new();
        match system::service_state(system::SERVICE) {
            ServiceState::Missing | ServiceState::Stopped => {}
            _ => {
                if self.ctx.dry_run {
                    self.would(&format!("stop the service \"{}\" (it is running)", system::SERVICE));
                } else if let Err(e) = system::stop_service(system::SERVICE, Duration::from_secs(30)) {
                    // Its process is ended below in any case.
                    log::say(&format!("  the service: {e}"));
                }
                stopped.push("the service");
            }
        }
        let schtasks = system::windows_dir().join(r"System32\schtasks.exe");
        if matches!(system::run_hidden(&schtasks, &["/Query", "/TN", system::SERVICE], Duration::from_secs(20)), Ok((0, _))) {
            if self.ctx.dry_run {
                self.would(&format!("end the logon task \"{}\" of an older install", system::SERVICE));
            } else {
                let ended = system::run_hidden(&schtasks, &["/End", "/TN", system::SERVICE], Duration::from_secs(20));
                log::say(&format!("  the logon task ended: {ended:?}"));
            }
        }
        if self.end(&dir.join("remoteman-host.exe"))? > 0 {
            stopped.push("the host");
        }
        if self.end(&dir.join(r"app\remoteman-host-app.exe"))? > 0 {
            stopped.push("Remoteman Host");
        }
        Ok(match stopped.as_slice() {
            [] => ("Not running".into(), None),
            list => ("Stopped".into(), Some(format!("Stopped: {}", list.join(", ")))),
        })
    }

    /// The files to install, over what is there.
    fn files(&mut self) -> StepResult {
        let archive = Archive::open(&self.ctx.source).map_err(|e| e.to_string())?;
        let dir = self.ctx.dir.clone();
        if self.ctx.dry_run {
            self.would(&format!("copy the files into {} (they are unpacked into {} instead)", self.ctx.real_dir.display(), dir.display()));
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;

        // Remoteman Host's folder (the viewer's: its whole folder, less the uninstaller and the
        // log) holds only this version's files: what an earlier one had and this one doesn't is
        // deleted (the rest of the host's install folder is left, installed.json above all,
        // which tells setup.ps1 what the earlier install made).
        let (stale_root, also_kept): (PathBuf, &[&str]) = match product() {
            Product::Host => (dir.join("app"), &[]),
            Product::Viewer => (dir.clone(), &["uninstall.exe", "setup.log"]),
        };
        if stale_root.exists() {
            let mut keep: std::collections::HashSet<String> = archive.index.payload.iter().map(|e| e.path.to_lowercase()).collect();
            keep.extend(also_kept.iter().map(|k| k.to_string()));
            let mut stale = 0;
            for file in walk(&stale_root) {
                let rel = file.strip_prefix(&dir).unwrap().to_string_lossy().to_lowercase();
                if !keep.contains(&rel) {
                    std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                    stale += 1;
                }
            }
            if stale > 0 {
                log::say(&format!("  {stale} files of the earlier version deleted"));
            }
        }

        let mut last = Instant::now() - Duration::from_secs(1);
        let emit = &mut self.emit;
        let unpacked = archive
            .unpack(&archive.index.payload, &dir, &mut |path| {
                if last.elapsed() > Duration::from_millis(100) {
                    last = Instant::now();
                    emit(Event::Detail(StepId::Files, path.to_string()));
                }
            })
            .map_err(|e| e.to_string())?;
        // Read back: every file there, its size and SHA-256 those of the index.
        self.detail(StepId::Files, "Checking each file");
        let mut bytes = 0u64;
        for file in &unpacked {
            let (size, sha) = archive::hash_file(&file.path).map_err(|e| format!("{}: {e}", file.path.display()))?;
            if size != file.size || sha != file.sha256 {
                return Err(format!("{} isn't what was written", file.path.display()));
            }
            bytes += size;
        }
        let line = format!("{} files, {:.1} MB, each checked", unpacked.len(), bytes as f64 / 1_048_576.0);
        log::say(&format!("  {line}"));
        Ok(("Copied".into(), Some(line)))
    }

    /// The first change: the install folder, the uninstaller in it and the Settings > Apps
    /// entry, so that whatever fails after this, what is there can be taken away again.
    fn register(&mut self) -> StepResult {
        let archive = Archive::open(&self.ctx.source).map_err(|e| e.to_string())?;
        let dir = self.ctx.dir.clone();
        if self.ctx.dry_run {
            // A dry run starts from an empty folder of its own.
            let _ = std::fs::remove_dir_all(&dir);
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        log::also(Some(dir.join("setup.log")));
        self.setup_log = true;
        log::say(&format!("{} {} into {}", product().setup_name(), archive.index.version, dir.display()));
        // A release that signs its files carries the uninstaller among them, signed: that one
        // is unpacked here, ahead of the rest. Otherwise it is written from this installer.
        let written = dir.join(crate::archive::UNINSTALLER);
        if archive.carries_uninstaller() {
            let carried: Vec<_> = archive.index.payload.iter().filter(|e| e.path.eq_ignore_ascii_case(crate::archive::UNINSTALLER)).cloned().collect();
            archive.unpack(&carried, &dir, &mut |_| {}).map_err(|e| format!("{}: {e}", written.display()))?;
        } else {
            archive.write_uninstaller(&written).map_err(|e| format!("{}: {e}", written.display()))?;
        }
        let check = Archive::open(&written).map_err(|e| format!("the uninstaller: {e}"))?;
        if check.index.ui.len() != archive.index.ui.len() || !check.index.payload.is_empty() {
            return Err("the uninstaller is incomplete".into());
        }

        let real = &self.ctx.real_dir;
        let sizes: std::collections::HashMap<&str, u64> = archive.index.streams.iter().flat_map(|s| &s.blobs).map(|b| (b.sha256.as_str(), b.size)).collect();
        let payload: u64 = archive.index.payload.iter().filter_map(|e| sizes.get(e.sha256.as_str())).sum();
        let size_kb = (payload + std::fs::metadata(&written).map(|m| m.len()).unwrap_or(0)) / 1024;
        let uninstaller = real.join("uninstall.exe");
        let icon = if product() == Product::Viewer { app_exe(real) } else { uninstaller.clone() };
        let key_path = system::uninstall_key();
        let hive = system::hive_name();
        let strings = [
            ("DisplayName", product().name().to_string()),
            ("DisplayVersion", self.facts.version.clone()),
            ("Publisher", "remoteman".to_string()),
            ("DisplayIcon", format!("{},0", icon.display())),
            ("InstallLocation", real.display().to_string()),
            ("UninstallString", format!("\"{}\" --uninstall", uninstaller.display())),
            ("QuietUninstallString", format!("\"{}\" --uninstall --silent", uninstaller.display())),
            ("InstallDate", log::stamp()[..10].replace('-', "")),
        ];
        let dwords = [("EstimatedSize", size_kb as u32), ("NoModify", 1), ("NoRepair", 1)];
        if self.ctx.dry_run {
            for (name, value) in &strings {
                self.would(&format!(r"set {hive}\{key_path}: {name} = {value}"));
            }
            for (name, value) in &dwords {
                self.would(&format!(r"set {hive}\{key_path}: {name} = {value} (DWORD)"));
            }
        } else {
            let key = system::create_key(&key_path).map_err(|e| e.to_string())?;
            for (name, value) in &strings {
                key.set_str(name, value).map_err(|e| e.to_string())?;
            }
            for (name, value) in &dwords {
                key.set_dword(name, *value).map_err(|e| e.to_string())?;
            }
        }
        // The Inno Setup installer's entry and its uninstaller go: this one is the uninstaller
        // now. Only those: its own uninstaller is never run (it would delete the host's state).
        let mut took_over = false;
        let host = product() == Product::Host;
        for view in [system::VIEW64, system::VIEW32].into_iter().filter(|_| host) {
            if system::open_key(system::INNO_KEY, view).is_some() {
                took_over = true;
                if self.ctx.dry_run {
                    self.would(&format!(r"delete HKLM\{} (the earlier installer's entry)", system::INNO_KEY));
                } else {
                    system::delete_key(system::INNO_KEY, view).map_err(|e| e.to_string())?;
                    log::say(&format!(r"  HKLM\{} deleted", system::INNO_KEY));
                }
            }
        }
        for name in ["unins000.exe", "unins000.dat", "unins000.msg"].into_iter().filter(|_| host) {
            let file = real.join(name);
            if file.exists() {
                took_over = true;
                if self.ctx.dry_run {
                    self.would(&format!("delete {}", file.display()));
                } else if std::fs::remove_file(&file).is_err() {
                    system::delete_at_restart(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                }
            }
        }
        Ok((
            "Added".into(),
            Some(if took_over { "uninstall.exe and the entry, in place of the earlier installer's, whose uninstaller is gone" } else { "uninstall.exe and the entry" }.to_string()),
        ))
    }

    /// setup.ps1 install or uninstall, as the Inno installer ran it: hidden PowerShell,
    /// `-ExecutionPolicy Bypass`, exit code 0, or 1 with the reason as the last line of
    /// setup.log. setup.log's new lines are shown as they come.
    fn setup(&mut self, verb: &str, id: StepId) -> StepResult {
        let script = self.ctx.dir.join("setup.ps1");
        let setup_log = self.ctx.dir.join("setup.log");
        let ps = system::powershell();
        let mut args: Vec<String> = ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &script.to_string_lossy(), verb].map(|s| s.to_string()).into();
        if verb == "install" {
            args.extend(self.ctx.service.setup_args());
        }
        if self.ctx.dry_run {
            self.would(&format!("run {} {} (hidden, in {})", ps.display(), args.join(" "), self.ctx.real_dir.display()));
            // What setup.ps1 would write, so that the page shows lines as it does.
            if self.ctx.dir.exists() {
                for line in ["(dry run) setup.ps1 would run here", "(dry run) the driver, the firewall rule and the service"] {
                    std::thread::sleep(Duration::from_millis(700));
                    append(&setup_log, line);
                    self.detail(id, line);
                }
                if self.ctx.fail_at.as_deref() == Some(id.key()) {
                    let this_run = std::fs::metadata(&setup_log).map(|m| m.len()).unwrap_or(0);
                    append(&setup_log, &format!("FAILED: a failure made with --fail-at {} (dry run)", id.key()));
                    return Err(last_reason(&setup_log, this_run).unwrap_or_default());
                }
            } else {
                std::thread::sleep(Duration::from_millis(1000));
                if self.ctx.fail_at.as_deref() == Some(id.key()) {
                    return Err(format!("a failure made with --fail-at {} (dry run)", id.key()));
                }
            }
            return Ok((if verb == "install" { "Installed" } else { "Removed" }.into(), None));
        }
        if !script.exists() {
            if verb == "uninstall" {
                log::say("  setup.ps1 isn't there: nothing it made is known");
                return Ok(("Skipped".into(), Some("setup.ps1 isn't there, so nothing it made is known".into())));
            }
            return Err(format!("{} is missing", script.display()));
        }
        // Where setup.log ends now: what this run of setup.ps1 writes comes after it (an earlier
        // install's lines, and its reasons, are before).
        let mut from = std::fs::metadata(&setup_log).map(|m| m.len()).unwrap_or(0);
        let this_run = from;
        let mut child = std::process::Command::new(&ps);
        {
            use std::os::windows::process::CommandExt;
            child
                .args(&args)
                .current_dir(&self.ctx.dir)
                .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
        }
        let mut child = child.spawn().map_err(|e| format!("PowerShell couldn't be started: {e}"))?;
        let mut output = String::new();
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let readers = [out.map(|o| Box::new(o) as Box<dyn Read + Send>), err.map(|e| Box::new(e) as Box<dyn Read + Send>)].map(|r| {
            std::thread::spawn(move || {
                let mut text = String::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_string(&mut text);
                }
                text
            })
        });
        let started = Instant::now();
        let code = loop {
            let ended = child.try_wait();
            // Its lines so far (after it ended: its last ones too).
            for line in new_lines(&setup_log, &mut from).into_iter().filter(|l| !ours(l)) {
                self.detail(id, strip_stamp(&line));
            }
            if let Ok(Some(status)) = ended {
                break status.code().unwrap_or(1);
            }
            if started.elapsed() > Duration::from_secs(15 * 60) {
                let _ = child.kill();
                return Err("setup.ps1 didn't finish within 15 minutes".into());
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        for r in readers {
            output.push_str(&r.join().unwrap_or_default());
        }
        // setup.ps1's FAILED line from this run, read before this program writes to setup.log
        // again (its own lines there are passed over in any case).
        let reason = last_reason(&setup_log, this_run);
        let output = output.trim();
        if !output.is_empty() {
            log::say(&format!("  PowerShell said: {output}"));
        }
        if code == 0 {
            return Ok((if verb == "install" { "Installed" } else { "Removed" }.into(), None));
        }
        // Without one (PowerShell couldn't run the script at all: blocked, or not valid), what
        // PowerShell said.
        let reason = match reason {
            Some(r) if !r.is_empty() => r,
            _ if !output.is_empty() => format!("PowerShell couldn't run setup.ps1: {}", powershell_reason(output)),
            _ => format!("setup.ps1 ended with {code}"),
        };
        Err(reason)
    }

    /// Looks for Steam's sound devices and says what it found (src/steam.rs). When Steam is here
    /// without them and the owner chose it, setup.ps1's `steam` verb installs them from Steam's
    /// own folder. It never fails the install: what went wrong is the step's line.
    fn steam(&mut self) -> StepResult {
        let found = crate::steam::detect(crate::steam::registry_steam_dir(), &crate::steam::driver_store());
        log::say(&format!("  Steam: {:?}", found));
        let (word, line) = crate::steam::say(&found);
        if !found.installable() {
            return Ok((word, Some(line)));
        }
        if !self.ctx.install_steam {
            log::say("  Steam's sound devices: not chosen, left alone");
            return Ok((word, Some(format!("{line} (You didn't choose to install them from your Steam folder.)"))));
        }
        let drivers = found.drivers_exe.clone().unwrap_or_default();
        if self.ctx.dry_run {
            // What would be installed, read from drivers.exe's directory (nothing is extracted).
            let listed = std::fs::File::open(&drivers).and_then(|mut f| crate::steam::appended_zip_names(&mut f));
            match listed {
                Ok(names) => self.would(&format!("install from {}: {}", drivers.display(), crate::steam::wanted(&names).join(", "))),
                Err(e) => log::say(&format!("  {} can't be read: {e}", drivers.display())),
            }
            self.would("run setup.ps1 steam (extract the .inf/.sys/.cat, pnputil /add-driver /install, make the devices)");
            return Ok(("Installed".into(), Some("Steam's Streaming Speakers and Microphone, from your Steam folder (dry run)".into())));
        }
        match self.setup("steam", StepId::Steam) {
            Ok(_) => {
                let now = crate::steam::detect(crate::steam::registry_steam_dir(), &crate::steam::driver_store());
                log::say(&format!("  Steam, after: {:?}", now));
                if now.microphone && now.speakers {
                    Ok(("Installed".into(), Some("Steam's Streaming Speakers and Streaming Microphone, from your Steam folder; they stay if remoteman is removed, Steam uses them too".into())))
                } else {
                    Ok(("Not installed".into(), Some(format!("setup.ps1 finished, but Windows doesn't list both drivers yet ({}).", crate::steam::say(&now).1))))
                }
            }
            Err(reason) => {
                log::say(&format!("  Steam's sound devices couldn't be installed: {reason}"));
                Ok(("Not installed".into(), Some(format!("They couldn't be installed from your Steam folder: {reason}. The rest of the install is not affected."))))
            }
        }
    }

    fn app(&mut self) -> StepResult {
        let exe = app_exe(&self.ctx.real_dir);
        let link = shortcut();
        if product() == Product::Viewer {
            let Some(link) = link else { return Err("Windows didn't say where your Start menu is".into()) };
            if self.ctx.dry_run {
                self.would(&format!("make the shortcut {} to {}", link.display(), exe.display()));
            } else {
                if let Some(folder) = link.parent() {
                    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
                }
                system::make_shortcut(&link, &exe, "remoteman: use your other computers from this PC").map_err(|e| format!("{}: {e}", link.display()))?;
            }
            return Ok(("Added".into(), None));
        }
        if self.facts.has_app {
            let command = format!("\"{}\" --background", exe.display());
            if self.ctx.dry_run {
                self.would(&format!(r"set HKLM\{}: {} = {command}", system::RUN_KEY, system::RUN_VALUE));
                if let Some(link) = &link {
                    self.would(&format!("make the shortcut {} to {}", link.display(), exe.display()));
                }
            } else {
                system::create_key(system::RUN_KEY).and_then(|k| k.set_str(system::RUN_VALUE, &command)).map_err(|e| e.to_string())?;
                if let Some(link) = &link {
                    system::make_shortcut(link, &exe, "Remoteman Host: let your devices use this PC").map_err(|e| format!("{}: {e}", link.display()))?;
                }
            }
            Ok(("Added".into(), None))
        } else {
            self.remove_app_entries()?;
            Ok(("Removed".into(), None))
        }
    }

    fn remove_app_entries(&mut self) -> Result<(), String> {
        let link = shortcut();
        // The start at sign-in is the host's app's only.
        let run = system::open_key(system::RUN_KEY, system::VIEW64).filter(|_| product() == Product::Host).and_then(|k| k.get_str(system::RUN_VALUE));
        if self.ctx.dry_run {
            if run.is_some() {
                self.would(&format!(r"delete {}\{}: {}", system::hive_name(), system::RUN_KEY, system::RUN_VALUE));
            }
            if let Some(link) = link.filter(|l| l.exists()) {
                self.would(&format!("delete {}", link.display()));
            }
            return Ok(());
        }
        if run.is_some()
            && let Some(key) = system::open_key_writable(system::RUN_KEY)
        {
            key.delete_value(system::RUN_VALUE).map_err(|e| e.to_string())?;
        }
        if let Some(link) = link.filter(|l| l.exists()) {
            std::fs::remove_file(&link).map_err(|e| format!("{}: {e}", link.display()))?;
        }
        Ok(())
    }

    // ---- Uninstalling ----

    fn close_app(&mut self) -> StepResult {
        let n = self.end(&app_exe(&self.ctx.real_dir))?;
        Ok(if n > 0 { ("Closed".into(), None) } else { ("Not open".into(), None) })
    }

    fn delete(&mut self) -> StepResult {
        let dir = self.ctx.dir.clone();
        // setup.log goes with the folder: kept in %TEMP% first.
        let setup_log = dir.join("setup.log");
        log::also(None);
        self.setup_log = false;
        if setup_log.exists() {
            let kept = std::env::temp_dir().join(format!("{}-removed.log", product().setup_name()));
            let _ = std::fs::copy(&setup_log, &kept);
            log::say(&format!("  setup.log kept as {}", kept.display()));
        }
        if self.ctx.dry_run {
            self.would(&format!("delete {} (here: {}, which is deleted)", self.ctx.real_dir.display(), dir.display()));
        }
        // Files in use go to a folder on the same drive (Windows' Temp; the user's in a dry run)
        // and when Windows restarts.
        let trash = system::private_dir(product().per_machine() && !self.ctx.dry_run).ok();
        let removed = system::remove_dir(&dir, trash.as_deref()).map_err(|e| e.to_string());
        if let Some(trash) = &trash
            && std::fs::remove_dir(trash).is_err()
        {
            let _ = system::delete_at_restart(trash);
        }
        let removed = removed?;
        self.at_restart = removed.at_restart.len();
        for p in &removed.at_restart {
            log::say(&format!("  deleted when Windows restarts: {}", p.display()));
        }
        Ok((
            "Deleted".into(),
            Some(match removed.at_restart.len() {
                0 => format!("{} files", removed.files),
                n => format!("{} files; {n} more when Windows restarts", removed.files),
            }),
        ))
    }

    fn entries(&mut self) -> StepResult {
        self.remove_app_entries()?;
        let ours = system::uninstall_key();
        let mut keys = vec![(ours.as_str(), system::VIEW64)];
        if product() == Product::Host {
            keys.extend([(system::INNO_KEY, system::VIEW64), (system::INNO_KEY, system::VIEW32)]);
        }
        for (path, view) in keys {
            if system::open_key(path, view).is_some() {
                if self.ctx.dry_run {
                    self.would(&format!(r"delete {}\{path}", system::hive_name()));
                } else {
                    system::delete_key(path, view).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(("Removed".into(), None))
    }
}

/// Every file under `dir`.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(_) => out.push(entry.path()),
                Err(_) => {}
            }
        }
    }
    out
}

fn append(file: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = write!(f, "{} {line}\r\n", log::stamp());
    }
}

/// The lines added to `file` since `from` (which moves on).
fn new_lines(file: &Path, from: &mut u64) -> Vec<String> {
    let Ok(mut f) = std::fs::File::open(file) else { return Vec::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len <= *from {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if f.seek(SeekFrom::Start(*from)).is_err() || f.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    // Whole lines only; a part line waits for the rest.
    let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else { return Vec::new() };
    *from += end as u64 + 1;
    String::from_utf8_lossy(&bytes[..end]).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

/// `2026-11-19T18:35:02 the rest` without its time.
fn strip_stamp(line: &str) -> String {
    let rest = match line.split_once(' ') {
        Some((stamp, rest)) if stamp.len() == 19 && stamp.as_bytes().get(10) == Some(&b'T') => rest,
        _ => line,
    };
    rest.strip_prefix("setup.exe: ").unwrap_or(rest).to_string()
}

/// A line this program wrote to setup.log (log.rs marks them), not setup.ps1.
fn ours(line: &str) -> bool {
    line.split_once(' ').is_some_and(|(_, rest)| rest.starts_with("setup.exe: "))
}

/// setup.ps1's reason for failing: its last line in setup.log after `from` (this run's part),
/// if that is its "FAILED:" line, without its time and "FAILED:".
fn last_reason(file: &Path, from: u64) -> Option<String> {
    let text = std::fs::read(file).ok()?;
    let text = String::from_utf8_lossy(text.get(from as usize..)?);
    let last = text.lines().map(str::trim).rev().find(|l| !l.is_empty() && !ours(l))?;
    strip_stamp(last).strip_prefix("FAILED: ").map(str::to_string)
}

/// The line that says what went wrong in PowerShell's own error (not "At ...:2 char:7", not
/// the "+ " lines under it).
fn powershell_reason(output: &str) -> String {
    let lines: Vec<&str> = output.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines
        .iter()
        .find(|l| !l.starts_with("At ") && !l.starts_with('+') && !l.starts_with("WARNING:"))
        .or(lines.first())
        .map(|l| l.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that set log.rs's global (the install folder's setup.log) one at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A new, empty folder for a test, standing in for the install folder.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rm-engine-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Not a dry run: what only a real install runs, in a folder of the test's own.
    fn real_in(dir: &Path, source: PathBuf) -> Ctx {
        Ctx { mode: Mode::Install, dry_run: false, fail_at: None, source, real_dir: dir.to_path_buf(), dir: dir.to_path_buf(), install_steam: false, service: ServiceOptions::default() }
    }

    fn facts() -> Facts {
        Facts { version: "9.9.9".into(), has_app: true, installed: None, app_installed: false }
    }

    /// setup.ps1 as the installer runs it (hidden PowerShell, -ExecutionPolicy Bypass, in the
    /// folder), with a stand-in that writes to setup.log as the real one does, prints a warning
    /// and some output, and fails: the reason is its FAILED line, though this program writes to
    /// setup.log too; its lines are shown as they come; exit 0 is done.
    #[test]
    fn setup_ps1_is_run_and_its_reason_read() {
        let _serial = SERIAL.lock().unwrap();
        let dir = folder("setup");
        std::fs::write(
            dir.join("setup.ps1"),
            "param([string]$Verb)\r\n\
             $log = Join-Path $PSScriptRoot 'setup.log'\r\n\
             function Say([string]$l) { Add-Content -Path $log -Value \"$(Get-Date -Format s) $l\" }\r\n\
             Say \"$Verb from $PSScriptRoot\"\r\n\
             Say 'driver signed by ABC'\r\n\
             Write-Warning 'a warning, as Stop-Service gives one'\r\n\
             Write-Output 'some output'\r\n\
             if ($Verb -eq 'install') { Say 'FAILED: pnputil did not take the driver'; exit 1 }\r\n\
             Say 'uninstalled'; exit 0\r\n",
        )
        .unwrap();
        log::also(Some(dir.join("setup.log")));
        let (ctx, facts) = (real_in(&dir, PathBuf::new()), facts());
        let mut events = Vec::new();
        let mut emit = |e: Event| events.push(e);
        let mut run = Run { ctx: &ctx, facts: &facts, emit: &mut emit, at_restart: 0, setup_log: true };
        let failed = run.setup("install", StepId::Setup);
        let removed = run.setup("uninstall", StepId::Unsetup);
        log::also(None);
        assert_eq!(failed, Err("pnputil did not take the driver".to_string()));
        assert_eq!(removed, Ok(("Removed".to_string(), None)));
        let lines: Vec<&str> = events.iter().filter_map(|e| if let Event::Detail(_, l) = e { Some(l.as_str()) } else { None }).collect();
        assert!(lines.contains(&"driver signed by ABC"), "{lines:?}");
        assert!(lines.contains(&"uninstalled"), "{lines:?}");
        // This program's own lines in setup.log (the warning PowerShell printed) are not shown
        // as setup.ps1's.
        assert!(!lines.iter().any(|l| l.contains("PowerShell said")), "{lines:?}");
        let text = std::fs::read_to_string(dir.join("setup.log")).unwrap();
        assert!(text.contains("setup.exe:   PowerShell said:"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The service's options reach setup.ps1 install as its parameters (a path with a space
    /// in it too), and nothing of them reaches uninstall.
    #[test]
    fn service_options_reach_setup_ps1() {
        let _serial = SERIAL.lock().unwrap();
        let dir = folder("setup-options");
        std::fs::write(
            dir.join("setup.ps1"),
            "param([string]$Verb, [string]$Trust = '', [string]$Encoder = '', [switch]$NoPair, [string]$RefineQp = '', [string]$RateBufferFps = '')\r\n\
             Add-Content -Path (Join-Path $PSScriptRoot 'setup.log') -Value \"$(Get-Date -Format s) $Verb trust=[$Trust] encoder=[$Encoder] nopair=[$NoPair] refineqp=[$RefineQp] ratebufferfps=[$RateBufferFps]\"\r\n\
             exit 0\r\n",
        )
        .unwrap();
        let trust = dir.join("a folder").join("trusted.txt");
        let (mut ctx, facts) = (real_in(&dir, PathBuf::new()), facts());
        ctx.service = ServiceOptions {
            trust: Some(trust.clone()),
            encoder: Some("d3d12".into()),
            no_pair: true,
            refine_qp: Some("20".into()),
            rate_buffer_fps: Some("0".into()),
        };
        let mut events = Vec::new();
        let mut emit = |e: Event| events.push(e);
        let mut run = Run { ctx: &ctx, facts: &facts, emit: &mut emit, at_restart: 0, setup_log: false };
        assert!(run.setup("install", StepId::Setup).is_ok());
        assert!(run.setup("uninstall", StepId::Unsetup).is_ok());
        let lines: Vec<&str> = events.iter().filter_map(|e| if let Event::Detail(_, l) = e { Some(l.as_str()) } else { None }).collect();
        assert_eq!(
            lines,
            [
                format!("install trust=[{}] encoder=[d3d12] nopair=[True] refineqp=[20] ratebufferfps=[0]", trust.display()).as_str(),
                "uninstall trust=[] encoder=[] nopair=[False] refineqp=[] ratebufferfps=[]"
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A setup.ps1 PowerShell can't run (here: not valid), in a folder whose setup.log ends with
    /// an earlier install's failure: the reason is what PowerShell said, not that old line.
    #[test]
    fn setup_ps1_that_cannot_run() {
        let _serial = SERIAL.lock().unwrap();
        let dir = folder("setup-broken");
        std::fs::write(dir.join("setup.ps1"), "param([string]$Verb)\r\nif ( {\r\n").unwrap();
        std::fs::write(dir.join("setup.log"), "2026-11-18T10:00:00 FAILED: an earlier install's reason\r\n").unwrap();
        log::also(Some(dir.join("setup.log")));
        let (ctx, facts) = (real_in(&dir, PathBuf::new()), facts());
        let mut emit = |_: Event| {};
        let mut run = Run { ctx: &ctx, facts: &facts, emit: &mut emit, at_restart: 0, setup_log: true };
        let failed = run.setup("install", StepId::Setup);
        log::also(None);
        let reason = failed.unwrap_err();
        assert!(reason.starts_with("PowerShell couldn't run setup.ps1: "), "{reason}");
        assert!(!reason.contains("earlier install"), "{reason}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Installing over an install: the files are replaced, installed.json (what the earlier
    /// install made, which setup.ps1 reads) is left, and what an earlier Remoteman Host had and
    /// this one doesn't is deleted.
    #[test]
    fn files_go_over_an_install() {
        let _serial = SERIAL.lock().unwrap();
        let dir = folder("files");
        let build = folder("files-build");
        let write = |root: &Path, rel: &str, bytes: &[u8]| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        };
        write(&build, r"runtime\a.dll", b"runtime dll");
        write(&build, r"payload\setup.ps1", b"param()");
        write(&build, r"payload\remoteman-host.exe", b"new host");
        write(&build, r"payload\app\a.dll", b"runtime dll");
        write(&build, r"payload\app\remoteman-host-app.exe", b"new app");
        write(&build, "stub.exe", b"MZ stub");
        let source = build.join("setup.exe");
        crate::archive::pack(&build.join("stub.exe"), Some(&build.join("runtime")), &build.join("payload"), "9.9.9", &source).unwrap();
        write(&dir, "installed.json", b"{\"driverInfs\":[\"oem42.inf\"]}");
        write(&dir, "remoteman-host.exe", b"old host");
        write(&dir, r"app\old.dll", b"an earlier runtime's");
        write(&dir, r"app\remoteman-host-app.exe", b"old app");

        let (ctx, facts) = (real_in(&dir, source), facts());
        let mut emit = |_: Event| {};
        let mut run = Run { ctx: &ctx, facts: &facts, emit: &mut emit, at_restart: 0, setup_log: false };
        let done = run.files();
        assert!(done.is_ok(), "{done:?}");
        assert_eq!(std::fs::read(dir.join("installed.json")).unwrap(), b"{\"driverInfs\":[\"oem42.inf\"]}");
        assert_eq!(std::fs::read(dir.join("remoteman-host.exe")).unwrap(), b"new host");
        assert_eq!(std::fs::read(dir.join(r"app\remoteman-host-app.exe")).unwrap(), b"new app");
        assert_eq!(std::fs::read(dir.join(r"app\a.dll")).unwrap(), b"runtime dll");
        assert!(!dir.join(r"app\old.dll").exists());
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&build).unwrap();
    }

    /// An installer that carries its uninstaller puts that one in the folder at the first
    /// change, before the files, as it is, and one that carries none writes its own.
    #[test]
    fn a_carried_uninstaller_is_there_from_the_first_change() {
        let _serial = SERIAL.lock().unwrap();
        let build = folder("carried-build");
        let write = |root: &Path, rel: &str, bytes: &[u8]| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        };
        write(&build, r"payload\setup.ps1", b"param()");
        write(&build, r"payload\remoteman-host.exe", b"host");
        write(&build, "stub.exe", b"MZ stub");
        for carried in [true, false] {
            let dir = folder(if carried { "carried" } else { "written" });
            let own = build.join("payload").join(crate::archive::UNINSTALLER);
            if carried {
                crate::archive::pack_uninstaller(&build.join("stub.exe"), "9.9.9", &own).unwrap();
            } else {
                let _ = std::fs::remove_file(&own);
            }
            let source = build.join("setup.exe");
            crate::archive::pack(&build.join("stub.exe"), None, &build.join("payload"), "9.9.9", &source).unwrap();
            let (mut ctx, facts) = (real_in(&dir, source), facts());
            ctx.dry_run = true;
            let mut emit = |_: Event| {};
            let mut run = Run { ctx: &ctx, facts: &facts, emit: &mut emit, at_restart: 0, setup_log: false };
            let done = run.register();
            assert!(done.is_ok(), "carried {carried}: {done:?}");
            let there = std::fs::read(dir.join(crate::archive::UNINSTALLER)).unwrap();
            assert_eq!(carried, std::fs::read(&own).is_ok_and(|bytes| bytes == there));
            assert!(Archive::open(&dir.join(crate::archive::UNINSTALLER)).unwrap().index.payload.is_empty());
            crate::log::also(None);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::remove_dir_all(&build).unwrap();
    }

    /// The viewer's installer: its steps are its user's own (no setup.ps1, no service), its
    /// files go over an install leaving only this version's (and the uninstaller and the log),
    /// and it can't be packed without the viewer's program.
    #[test]
    fn the_viewer_installs_its_folder_alone() {
        let _serial = SERIAL.lock().unwrap();
        crate::TEST_PRODUCT.with(|p| p.set(Some(Product::Viewer)));
        let dir = folder("viewer-files");
        let build = folder("viewer-build");
        let write = |root: &Path, rel: &str, bytes: &[u8]| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        };
        write(&build, r"runtime\a.dll", b"runtime dll");
        write(&build, r"payload\remoteman.exe", b"new viewer");
        write(&build, r"payload\a.dll", b"runtime dll");
        write(&build, r"payload\licenses\LICENSE.txt", b"MIT");
        write(&build, "stub.exe", b"MZ stub");
        write(&build, r"no-viewer\setup.ps1", b"param()");
        let source = build.join("setup.exe");
        let refused = crate::archive::pack(&build.join("stub.exe"), Some(&build.join("runtime")), &build.join("no-viewer"), "9.9.9", &source).err().map(|e| e.to_string());
        assert!(refused.as_deref().unwrap_or_default().contains("remoteman.exe"), "{refused:?}");
        crate::archive::pack(&build.join("stub.exe"), Some(&build.join("runtime")), &build.join("payload"), "9.9.9", &source).unwrap();
        write(&dir, "remoteman.exe", b"old viewer");
        write(&dir, "avcodec-62.dll", b"an earlier FFmpeg");
        write(&dir, "uninstall.exe", b"the uninstaller");
        write(&dir, "setup.log", b"the log");

        let ctx = real_in(&dir, source);
        let facts = Facts { version: "9.9.9".into(), has_app: false, installed: None, app_installed: false };
        let ids: Vec<StepId> = plan(&ctx, &facts).iter().map(|s| s.id).collect();
        assert_eq!(ids, [StepId::Stop, StepId::Register, StepId::Files, StepId::App]);
        let uninstalling = Ctx { mode: Mode::Uninstall, ..ctx.clone() };
        let ids: Vec<StepId> = plan(&uninstalling, &facts).iter().map(|s| s.id).collect();
        assert_eq!(ids, [StepId::CloseApp, StepId::Delete, StepId::Entries]);
        assert_eq!(app_exe(&dir), dir.join("remoteman.exe"));

        let mut emit = |_: Event| {};
        let mut run = Run { ctx: &ctx, facts: &facts, emit: &mut emit, at_restart: 0, setup_log: false };
        let done = run.files();
        crate::TEST_PRODUCT.with(|p| p.set(None));
        assert!(done.is_ok(), "{done:?}");
        assert_eq!(std::fs::read(dir.join("remoteman.exe")).unwrap(), b"new viewer");
        assert_eq!(std::fs::read(dir.join(r"licenses\LICENSE.txt")).unwrap(), b"MIT");
        assert!(!dir.join("avcodec-62.dll").exists());
        assert!(dir.join("uninstall.exe").exists() && dir.join("setup.log").exists());
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&build).unwrap();
    }

    /// The Start menu's shortcut, written into a folder of the test's own.
    #[test]
    fn shortcuts_are_written() {
        let dir = folder("shortcut");
        let link = dir.join("Remoteman Host.lnk");
        let target = system::windows_dir().join(r"System32\notepad.exe");
        system::make_shortcut(&link, &target, "a test").unwrap();
        assert!(std::fs::metadata(&link).unwrap().len() > 100);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stamps_come_off() {
        assert_eq!(strip_stamp("2026-11-19T18:35:02 FAILED: no driver"), "FAILED: no driver");
        assert_eq!(strip_stamp("2026-11-19T18:35:02 setup.exe: step: Files"), "step: Files");
        assert_eq!(strip_stamp("no stamp here"), "no stamp here");
    }

    #[test]
    fn reasons_are_the_last_line() {
        let dir = std::env::temp_dir().join(format!("rm-setup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("setup.log");
        std::fs::write(&log, "2026-11-19T18:35:01 install from C:\\x\r\n2026-11-19T18:35:02 FAILED: pnputil did not take the driver\r\n\r\n").unwrap();
        assert_eq!(last_reason(&log, 0).unwrap(), "pnputil did not take the driver");
        // Only this run's part counts.
        let len = std::fs::metadata(&log).unwrap().len();
        assert_eq!(last_reason(&log, len), None);
        assert_eq!(powershell_reason("At C:\\x\\setup.ps1:2 char:7\n+  if ( {\n+       ~\nMissing closing ')' after expression.\n    + CategoryInfo : ParserError"), "Missing closing ')' after expression.");
        let mut from = 0;
        assert_eq!(new_lines(&log, &mut from).len(), 2);
        assert!(new_lines(&log, &mut from).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
