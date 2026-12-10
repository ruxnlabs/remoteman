//! On Windows: the exe's icon and version information. Its manifest (per-monitor DPI awareness,
//! Common Controls 6, as the invoker) is GPUI's, which `gpui_platform` embeds. Elsewhere the crate
//! is a stub and this does nothing.
//!
//! The build dependencies are Windows-only, so the code that uses them is compiled only when the
//! build itself runs on Windows (a build script is compiled for the machine that builds).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("windows") {
        return;
    }
    #[cfg(windows)]
    windows_only();
}

#[cfg(windows)]
fn windows_only() {
    let mut res = winresource::WindowsResource::new();
    // The exe's icon (its first, which the taskbar, Start, Alt+Tab and the full-screen window
    // use): the viewer's app icon, made by assets/make-icon.ps1.
    println!("cargo:rerun-if-changed=assets/viewer.ico");
    let icon = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/viewer.ico");
    res.set_icon(icon.to_str().expect("icon path"));
    res.set("ProductName", "remoteman");
    res.set("FileDescription", "remoteman");
    res.set("OriginalFilename", "remoteman.exe");
    res.set("InternalName", "remoteman");
    res.compile().expect("embed the app's version information");
}
