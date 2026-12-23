//! remoteman for Linux: the viewer, on GPUI in Guesthouse's look, as on Windows.
//!
//!     remoteman [HOST:PORT] [--pair] [--size WxH] [--scale S] [--refresh HZ]
//!               [--decoders av1,hevc444,hevc] [--state DIR]
//!               [--placement extend|main|only|mirror] [--hover-bar yes|no] [--theme light|dark]
//!
//! Without a host it opens on the list of paired computers. With one it connects at once;
//! `--pair` then trusts the computer if it isn't known yet (it must be in pairing mode).
//! `--placement`: this window as an extra display beside the other computer's own, as its main
//! display, or as its only one. `--hover-bar yes`: the session's bar hidden while connected; it
//! comes out when the pointer reaches the top edge. Both can be changed in the window, and are
//! remembered.
//!
//! For testing: `--quit-after SECONDS` leaves by itself and prints what it saw; the window is
//! read and pressed through REMOTEMAN_UI_DRIVE (crates/remoteman-ui/src/drive.rs).
//!
//! The window, its pages and dialogs are the viewer's shared ones (crates/remoteman-viewer-app);
//! here are the engine they show (`engine`), the session's layer over the picture
//! (`session_view`), and the parts under them: `store` (what is remembered), `stream` and
//! `decode` (the picture), `status` (why there is no session), `nearby`, `keyring`, `gpu`,
//! `features` (what isn't built yet).

// The session's state is one long `json!`.
#![recursion_limit = "256"]

mod cuda_export;
mod decode;
mod engine;
mod features;
mod gpu;
mod hyprland;
mod input;
mod keyring;
mod nearby;
mod relay_cmds;
mod present;
mod session_view;
mod status;
mod store;
mod stream;

use std::path::PathBuf;

use remoteman_core::{Chroma, Codec, Mode, Placement};

#[derive(Clone)]
pub struct Args {
    host: Option<String>,
    pair: bool,
    size: Option<(u32, u32)>,
    scale: Option<f32>,
    refresh: Option<u32>,
    decoders: Vec<Mode>,
    state: PathBuf,
    quit_after: Option<u32>,
    /// Where the display sits among the other computer's own, if said on the command line.
    placement: Option<Placement>,
    /// Hide the window's bar while connected, if said on the command line.
    hover_bar: Option<bool>,
    /// Light or dark, whatever the desktop says.
    theme: remoteman_ui::ThemeFlavor,
    /// Start with the computer's sound on.
    sound: bool,
    /// Play the sound on this PipeWire node only, instead of the default output (for tests).
    sound_to: Option<String>,
    /// Start with this device's microphone on.
    mic: bool,
    /// Record this PipeWire node only, instead of the default microphone (for tests).
    mic_from: Option<String>,
    /// Start with this device's camera on.
    camera: bool,
    /// Read this PipeWire camera node only, instead of the default camera (for tests).
    camera_from: Option<String>,
    /// Optional CLI override for self-hosted WAN relay.
    relay: Option<remoteman_core::RelayConfig>,
}

/// The placements, as they are written on the command line and in the state folder.
pub const PLACEMENTS: [(Placement, &str); 4] = [(Placement::Extend, "extend"), (Placement::Main, "main"), (Placement::Only, "only"), (Placement::Mirror, "mirror")];

fn parse_args() -> anyhow::Result<Args> {
    use anyhow::Context;
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/state")).join("remoteman");
    let mut a = Args { host: None, pair: false, size: None, scale: None, refresh: None, decoders: Vec::new(), state, quit_after: None, placement: None, hover_bar: None, theme: remoteman_ui::ThemeFlavor::System, sound: false, sound_to: None, mic: false, mic_from: None, camera: false, camera_from: None, relay: None };
    let (mut r_addr, mut r_tls, mut r_tls_fp, mut r_token) = (None::<String>, None::<String>, None::<String>, None::<String>);
    let mut decoders = "av1,hevc444,hevc".to_owned();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--pair" => a.pair = true,
            "--size" => {
                let v = value()?;
                let (w, h) = v.split_once('x').context("--size WxH")?;
                a.size = Some((w.parse()?, h.parse()?));
            }
            "--scale" => a.scale = Some(value()?.parse()?),
            "--refresh" => a.refresh = Some(value()?.parse()?),
            "--decoders" => decoders = value()?,
            "--state" => a.state = value()?.into(),
            "--quit-after" => a.quit_after = Some(value()?.parse()?),
            "--placement" => {
                let v = value()?;
                a.placement = Some(PLACEMENTS.iter().find(|p| p.1 == v).context("--placement extend, main, only or mirror")?.0);
            }
            "--hover-bar" => a.hover_bar = Some(value()? == "yes"),
            "--theme" => {
                a.theme = match value()?.as_str() {
                    "light" => remoteman_ui::ThemeFlavor::Light,
                    "dark" => remoteman_ui::ThemeFlavor::Dark,
                    _ => anyhow::bail!("--theme light or dark"),
                }
            }
            "--sound" => a.sound = true,
            "--sound-to" => a.sound_to = Some(value()?),
            "--mic" => a.mic = true,
            "--mic-from" => a.mic_from = Some(value()?),
            "--camera" => a.camera = true,
            "--camera-from" => a.camera_from = Some(value()?),
            "--relay" => r_addr = Some(value()?),
            "--relay-tls" => r_tls = Some(value()?),
            "--relay-tls-fp" => r_tls_fp = Some(value()?),
            "--relay-token" => r_token = Some(value()?),
            other if other.starts_with("--") => anyhow::bail!("unknown option {other}"),
            host => a.host = Some(host.to_owned()),
        }
    }
    for d in decoders.split(',') {
        a.decoders.push(match d {
            "av1" => Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
            "hevc444" => Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
            "hevc" => Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
            other => anyhow::bail!("unknown decoder {other}"),
        });
    }
    if r_addr.is_some() || r_tls.is_some() || r_tls_fp.is_some() || r_token.is_some() {
        a.relay = Some(remoteman_core::RelayConfig { addr: r_addr.unwrap_or_default(), tls_addr: r_tls, tls_cert_fp: r_tls_fp, token: r_token }.normalized());
    }
    Ok(a)
}

/// Microseconds on the monotonic clock, the one Wayland's presentation times are on.
pub fn monotonic_us() -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime fills the structure given.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec * 1_000_000 + t.tv_nsec / 1000
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
    Ok(a) => a,
        Err(e) => {
            eprintln!("remoteman: {e:#}");
            std::process::exit(2);
        }
    };
    // On a computer with two graphics cards, the discrete one unless the settings say otherwise.
    // (Before any other thread: it sets variables the graphics drivers read.)
    gpu::start_on(store::Store::load(&args.state).settings.graphics);
    if let Err(why) = remoteman_ui::check_window() {
        eprintln!("remoteman: {why}");
        std::process::exit(1);
    }
    let options = remoteman_viewer_app::Options {
        theme: args.theme,
        window: None,
        engine: std::env::args().skip(1).collect(),
        state: args.state.clone(),
        app_id: Some("dev.remoteman.Viewer"),
        session: Some(session_view::render),
    };
    let platform = Box::new(engine::Linux { engine: engine::Engine::new(args) });
    remoteman_viewer_app::run(options, platform);
    // Not a return: nothing still running (a stuck decoder, the core's threads) may keep the
    // process alive.
    // Without the libraries' exit handlers: everything of the viewer's is shut down by now,
    // and NVIDIA's Vulkan driver, tearing itself down at exit while its own threads still run,
    // can crash the process on its way out (seen on COSMIC).
    use std::io::Write;
    let _ = std::io::stdout().flush();
    // SAFETY: ends the process; nothing after it runs.
    unsafe { libc::_exit(remoteman_viewer_app::exit_code()) }
}
