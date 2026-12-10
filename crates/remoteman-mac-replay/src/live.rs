#[cfg(target_os = "macos")]
#[path = "mac_platform.rs"]
mod mac;
#[cfg(target_os = "macos")]
mod settings;

#[cfg(target_os = "macos")]
fn main() {
    mac::run()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This viewer requires macOS.");
    std::process::exit(1);
}
