//! Prints what this device's controllers would send to a computer, for a number of seconds (10
//! unless one is given), then what ending the session sends:
//!
//!     cargo run --release -p remoteman-gamepad --example watch -- 20

#[cfg(any(target_os = "linux", windows))]
fn main() {
    use std::sync::Arc;

    let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let session = Arc::new(());
    let pads = remoteman_gamepad::Pads::start(|_: &(), event| println!("{event:?}"), |line| println!("{line}"));
    pads.update(Some(&session));
    std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    pads.leave();
}

#[cfg(not(any(target_os = "linux", windows)))]
fn main() {}
