//! `remoteman-tray`: the Linux host's face for its owner, Remoteman Host.
//!
//!     remoteman-tray [--background] [--page sharing|devices|about] [--theme light|dark]
//!                    [--quit-after SECONDS]
//!
//! An icon in the top bar (where the desktop shows such icons) with a menu that says how
//! things stand and holds the few things done often, and a window with the paired devices and
//! the switches. The host itself is a user service; this program starts and stops it and talks
//! to it (see host.rs), so the computer stays shared when this program is closed or fails, and
//! opening it never starts sharing by itself.
//!
//! The window is GPUI with remoteman-ui, in Guesthouse's look, as Remoteman Host on Windows is
//! (crates/remoteman-host-app-windows). The app lives in core.rs: the window (window.rs) is only
//! drawn from it, and is opened anew each time it is wanted, since GPUI ends its loop when its
//! last window closes. One Remoteman Host runs a user (instance.rs): opening it again brings the
//! window of the one that runs.
//!
//! Where the whole-computer host is installed, its daemon looks for updates and installs them
//! (crates/remoteman-daemon/src/updater.rs); this program shows how they stand, with Check Now,
//! Install and the switch to install them by themselves. The install keeps the AppImage beside
//! the programs, and this program runs from that copy whenever it isn't older than this one
//! (`system::better_appimage`): opened from another AppImage it moves there at once, and when an
//! update has replaced the copy it moves to the new one. So the app is updated with the host.
//! Opened from any other AppImage, it updates that AppImage itself (core.rs, `own_changed`, and
//! crates/remoteman-update/src/appimage.rs): the new version is put in its place, and this
//! program restarts into it, the sharing service with it once no device is connected.
//!
//! `--background` starts with the icon only (for starting at login). For tests:
//! `REMOTEMAN_HOST_SOCKET` and `REMOTEMAN_HOST_UNIT` point it at a host other than the everyday
//! one, `REMOTEMAN_NO_SWITCH` keeps it in the AppImage it was opened from, `REMOTEMAN_UI_DRIVE`
//! lets a script read and press the window (remoteman-ui's drive.rs), and `--quit-after` leaves
//! by itself, saying `ended`.

mod core;
mod host;
mod instance;
mod notify;
mod relay_dialog;
mod system;
mod tray;
mod window;

use std::sync::mpsc;

use crate::core::{Action, Controller, MainAsk, Page};
use crate::system::{say, say_err};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let background = args.iter().any(|a| a == "--background");
    let page = value("--page").and_then(|p| Page::from_tag(&p));
    let theme = match value("--theme").as_deref() {
        Some("dark") => remoteman_ui::ThemeFlavor::Dark,
        Some("light") => remoteman_ui::ThemeFlavor::Light,
        _ => remoteman_ui::ThemeFlavor::System,
    };
    let quit_after = value("--quit-after").and_then(|s| s.parse::<f64>().ok());
    system::wait_for_the_one_before();
    // Opened from another AppImage than the whole-computer install's, which isn't older: that
    // one runs instead (its updates keep it up to date).
    if std::env::var_os("REMOTEMAN_NO_SWITCH").is_none()
        && let Some(better) = system::better_appimage()
    {
        use std::os::unix::process::CommandExt;
        let e = system::command_for(&better).args(&args).exec();
        say_err(format_args!("remoteman-tray: couldn't run {} ({e}); this one goes on", better.display()));
    }

    // One of it: opening it again brings the window of the one that runs.
    let place = instance::place();
    let first = match instance::claim(&place) {
        Ok(instance::Claim::First(first)) => Some(first),
        Ok(instance::Claim::Running) => {
            // From sign-in, a second one asks for nothing.
            if !background && let Err(e) = instance::send(&place, page.map_or("window", Page::tag)) {
                say_err(format_args!("remoteman-tray: another Remoteman Host runs but didn't answer ({e})"));
            }
            return;
        }
        Err(e) => {
            say_err(format_args!("remoteman-tray: couldn't tell whether another Remoteman Host runs ({e}); this one goes on"));
            None
        }
    };

    // Where GPUI can't draw a window, say why before it starts, and go on with the icon.
    let can_draw = match remoteman_ui::check_window() {
        Ok(()) => true,
        Err(e) => {
            say_err(format_args!("remoteman-tray: no window ({e})"));
            false
        }
    };

    // An entry that opens this program at sign-in names the AppImage to start from now on.
    if system::autostart().exists()
        && let Err(e) = system::set_autostart(true)
    {
        say_err(format_args!("remoteman-tray: the entry that opens it at sign-in couldn't be written ({e})"));
    }

    let (main, asks) = mpsc::channel::<MainAsk>();
    let ctrl = Controller::start(page.unwrap_or(Page::Sharing), background, main.clone());
    if let Some(first) = first {
        let ctrl = ctrl.clone();
        first.listen(move |line| ctrl.act(Action::Open(Page::from_tag(&line))));
    }
    if let Some(seconds) = quit_after {
        let (main, ctrl) = (main.clone(), ctrl.clone());
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
            // The window sees it too, and ends GPUI's loop.
            ctrl.core().quit = true;
            let _ = main.send(MainAsk::Quit);
        });
    }
    let has_icon = ctrl.core().has_icon;
    if !background || !has_icon {
        ctrl.act(Action::Open(None));
    }
    say(format_args!("started{}", if background { " in the background" } else { "" }));

    // The main thread is GPUI's: a window each time one is asked for, until the app ends.
    while let Ok(MainAsk::Open) = asks.recv() {
        if ctrl.core().quit {
            break;
        }
        if can_draw {
            window::run(ctrl.clone(), theme);
        } else {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        ctrl.act(Action::WindowClosed);
        say(format_args!("window: closed{}", if ctrl.core().has_icon { " (the icon stays)" } else { "" }));
        if ctrl.core().quit {
            break;
        }
    }
    ctrl.core().quit = true;
    ctrl.remove_icon();
    say(format_args!("ended"));
    // Not a return: nothing still running (a host's thread asking it, the bus's) may keep the
    // process alive.
    std::process::exit(0);
}
