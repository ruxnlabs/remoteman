//! remoteman's shared GPUI interface, in Guesthouse's look.
//!
//! - `theme`: the palette (Dark, Light, Custom; accent; Frosted Glass, Subtle, Solid);
//! - `components`: cards, setting rows, buttons, switches, badges, banners;
//! - `setup`: the installers' window: titlebar, page, steps;
//! - `app_window`: an app's main window: titlebar, sidebar, cards of rows, switches, dialog, toast;
//! - `text_input`: a one-line text field;
//! - `window_buttons`: the window's minimize, maximize and close buttons, drawn;
//! - `window_placement`: a new window centred on the monitor under the pointer;
//! - `drive`: a test script's way to read and press what a window shows (GPUI has no UI Automation).
//!
//! The interface parts need GPUI, which this crate takes on Windows only for now; elsewhere only
//! the theme's choices (which are saved in settings) are here.

#[cfg(windows)]
pub mod app_window;
#[cfg(windows)]
pub mod components;
#[cfg(windows)]
pub mod drive;
#[cfg(windows)]
pub mod setup;
#[cfg(windows)]
pub mod text_input;
pub mod theme;
#[cfg(windows)]
pub mod window_buttons;
#[cfg(windows)]
pub mod window_placement;

pub use theme::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor};
#[cfg(windows)]
pub use theme::{Palette, resolve_flavor};
