//! On Windows: the exe's icon, version information and manifest (per-monitor DPI awareness, as
//! GPUI draws in real pixels, and Common Controls 6). Elsewhere the crate is a stub and this does
//! nothing.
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
    res.set_manifest(MANIFEST);
    res.compile().expect("embed the app's version information");
}

#[cfg(windows)]
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
    <asmv3:application>
        <asmv3:windowsSettings>
            <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
            <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
        </asmv3:windowsSettings>
    </asmv3:application>
    <dependency>
        <dependentAssembly>
            <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
                processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*" />
        </dependentAssembly>
    </dependency>
</assembly>"#;
