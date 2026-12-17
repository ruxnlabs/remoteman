//! Usage: hid-viewer-compare.exe abba > NEW.csv 2> NEW.log
//! One foreground confirmation for exactly three Array/HID/HID/Array blocks.
//! Keep hands off the controls until the window closes. Esc cancels.

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
#[path = "hid-lab/plan.rs"]
mod plan;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
#[path = "hid-lab/window.rs"]
mod window;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
const VIEWER_TRIAL: bool = true;
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
const VIEWER_COMPARISON: bool = true;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
fn main() -> anyhow::Result<()> {
    window::run()
}

#[cfg(not(any(test, all(windows, target_arch = "x86_64"))))]
fn main() {
    eprintln!("hid-viewer-compare requires Windows x64.");
}
