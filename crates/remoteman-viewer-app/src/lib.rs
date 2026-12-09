//! The viewer's window, for Windows and Linux alike: the pages (`pages.rs`), the dialogs
//! (`dialogs.rs`) and the view that holds them (`view.rs`), over the platform's engine.

#[cfg(any(windows, target_os = "linux"))]
mod dialogs;
#[cfg(any(windows, target_os = "linux"))]
mod pages;
#[cfg(any(windows, target_os = "linux"))]
mod view;

#[cfg(any(windows, target_os = "linux"))]
pub use view::{J, Notify, Options, Platform, SIZE, SessionView, Viewer, cmd, exit_code, run};
