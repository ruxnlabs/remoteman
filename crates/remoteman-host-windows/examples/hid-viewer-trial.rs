//! Usage: hid-viewer-trial.exe once > NEW.csv 2> NEW.log
//! One supervised Shift-drag inside the foreground test window. The operator
//! points to START and confirms two separate prompts through the Viewer.
//! Consent is outside the measurement. Only the fixed HID sequence is run.
//! Close other apps and leave the mouse still. Esc cancels the test.

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
#[path = "hid-lab/plan.rs"]
mod plan;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
#[path = "hid-lab/window.rs"]
mod window;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
const VIEWER_TRIAL: bool = true;
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
const VIEWER_COMPARISON: bool = false;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
fn main() -> anyhow::Result<()> {
    window::run()
}

#[cfg(not(any(test, all(windows, target_arch = "x86_64"))))]
fn main() {
    eprintln!("hid-viewer-trial requires Windows x64.");
}
