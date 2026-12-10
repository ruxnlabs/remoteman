#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
fn main() {
    macos::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This replay uses Apple's VideoToolbox and Metal and requires macOS.");
    std::process::exit(1);
}
