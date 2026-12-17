//! Usage: hid-lab.exe separate|array|combined|hid  or  hid-lab.exe abba [1|2|3]
//! One trial or up to three Array/Hid/Hid/Array blocks in the same window.
//! For EACH trial put the pointer in START and tap Space locally in the
//! foreground window. Leave the devices alone until the next prompt or exit.
//! Esc cancels. Use an isolated, single-monitor Windows x64 test desktop.
//!
//! Separate confirms A before a positionless press. Array and Combined
//! position both button edges, with two INPUTs or one MOVE | edge INPUT
//! per call. HID uses the lab device throughout.
//! Every mode then waits for the actual press, drags to B, waits for the
//! held move and releases there. The only key sent is left Shift.
//!
//! stdout records a CSV block per trial. Each #call line gives the actual
//! step and QPC before and after the API and after any pending I/O completes.
//! Message rows time dequeue and entry into this HWND's window procedure.
//! The original us column still measures call start to dequeue.
//! The HID reports have no tags. Matching uses the fixed sequence, positions
//! and button state. Windows can merge moves or deliver additional ones.
//! This measures neither rendering nor hardware latency. Both APIs affect
//! the desktop. Focus checks cannot revoke input already submitted.

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
#[path = "hid-lab/plan.rs"]
mod plan;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
#[path = "hid-lab/window.rs"]
mod window;

// The normal lab always requires a hardware Space press at the console.
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
const VIEWER_TRIAL: bool = false;
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
const VIEWER_COMPARISON: bool = false;

#[cfg(all(windows, target_arch = "x86_64", not(test)))]
fn main() -> anyhow::Result<()> {
    window::run()
}

#[cfg(not(any(test, all(windows, target_arch = "x86_64"))))]
fn main() {
    eprintln!("hid-lab requires Windows x64.");
}
