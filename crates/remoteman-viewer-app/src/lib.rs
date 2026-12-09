//! The viewer's window, for Windows, Linux and macOS: the pages (`pages.rs`), the dialogs
//! (`dialogs.rs`) and the view that holds them (`view.rs`), over the platform's engine.

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod dialogs;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod pages;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod view;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use view::{J, Notify, Options, Platform, SIZE, SessionView, Viewer, cmd, exit_code, run};
