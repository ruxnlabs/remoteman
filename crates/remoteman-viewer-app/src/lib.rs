//! The viewer's window, for Windows, Linux and macOS: the pages (`pages.rs`), the dialogs
//! (`dialogs.rs`) and the view that holds them (`view.rs`), over the platform's engine.

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod dialogs;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod overview;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod pages;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod relay_ui;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod view;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use view::{J, Notify, Options, Platform, SIZE, SessionView, Viewer, cmd, label, uses_german, exit_code, open_viewer_window, run};

#[cfg(target_os = "macos")]
pub use view::set_german;

/// Format only the selected localized template, preserving names and addresses verbatim.
#[macro_export]
macro_rules! localized_format {
    ($english:literal, $german:literal $(, $arg:expr)* $(,)?) => {
        if $crate::uses_german() {
            format!($german $(, $arg)*)
        } else {
            format!($english $(, $arg)*)
        }
    };
}
