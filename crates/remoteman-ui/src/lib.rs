//! remoteman's shared GPUI interface, in Guesthouse's look.
//!
//! - `theme`: the palette (Dark, Light, Custom; accent; Frosted Glass, Subtle, Solid);
//! - `components`: cards, setting rows, buttons, switches, badges, banners;
//! - `shell`: Guesthouse's unified 52px title bar, floating bottom bar, and window shell;
//! - `setup`: the installers' window: titlebar, page, steps;
//! - `app_window`: an app's main window: titlebar, sidebar, cards of rows, switches, dialog, toast;
//! - `text_input`: a one-line text field;
//! - `window_buttons`: the window's minimize, maximize and close buttons, drawn;
//! - `window_placement`: a new window centred on the monitor under the pointer;
//! - `drive`: a test script's way to read and press what a window shows (GPUI has no UI Automation).
//!
//! On Linux, from Guesthouse's Linux app: `frame` (the shadow, edges and moving the window draws
//! itself, as Wayland compositors such as GNOME's draw no frame), blur behind it, the desktop's
//! button layout, the file chooser portal, a token for another program's window to take the focus
//! with, and [`check_window`] (GPUI panics where it can't draw a window).
//!
//! The interface parts need GPUI, which this crate takes on Windows, Linux and macOS; elsewhere only
//! the theme's choices (which are saved in settings) are here.

#[cfg(target_os = "linux")]
pub mod activation;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod app_window;
#[cfg(target_os = "linux")]
mod client_frame;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod components;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod drive;
#[cfg(target_os = "linux")]
pub mod file_chooser;
#[cfg(any(windows, target_os = "linux"))]
pub mod setup;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod shell;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod text_input;
pub mod theme;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod window_buttons;
#[cfg(target_os = "linux")]
mod window_check;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod window_placement;

pub use theme::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use theme::{Palette, resolve_flavor};

/// The window's frame on Linux, which the window draws itself.
#[cfg(target_os = "linux")]
pub mod frame {
    pub use crate::client_frame::{INSET, corner_radius, drag_to_move, framed, framed_with};
    pub use crate::desktop::{blur_offered, watch_button_layout};
}

/// Why a window can't open here.
#[derive(Debug)]
pub enum NoWindow {
    /// Neither `WAYLAND_DISPLAY` nor `DISPLAY` is set.
    NoDisplay,
    /// The display named doesn't answer.
    NoCompositor(String),
    /// No graphics device to draw the window with: no Vulkan or OpenGL driver, or none for this GPU.
    NoGpu(String),
}

impl std::fmt::Display for NoWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDisplay => write!(f, "no display to open the window on (neither WAYLAND_DISPLAY nor DISPLAY is set)"),
            Self::NoCompositor(why) => write!(f, "can't reach the display: {why}"),
            Self::NoGpu(why) => write!(
                f,
                "no graphics device can draw the window ({why}); the window draws with Vulkan or OpenGL, so this computer needs a driver for its GPU (Mesa's, or the GPU maker's)"
            ),
        }
    }
}

impl std::error::Error for NoWindow {}

/// Whether GPUI can open a window here. Call it first: where it can't, the window doesn't open, and
/// this says why before GPUI starts. On Linux it asks for the display and a graphics device as GPUI
/// will; elsewhere it is always `Ok`.
pub fn check_window() -> Result<(), NoWindow> {
    #[cfg(target_os = "linux")]
    return window_check::check();
    #[cfg(not(target_os = "linux"))]
    Ok(())
}
