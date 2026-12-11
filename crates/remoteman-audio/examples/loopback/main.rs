#[cfg(not(any(windows, target_os = "android")))]
mod pipewire;

#[cfg(not(any(windows, target_os = "android")))]
fn main() {
    pipewire::run();
}

#[cfg(any(windows, target_os = "android"))]
fn main() {
    eprintln!("The loopback example requires a PipeWire session.");
    std::process::exit(1);
}
