//! On Windows: each program's icon, version information and manifest (per-monitor DPI awareness,
//! as GPUI draws in real pixels, and Common Controls 6 for the message boxes). Elsewhere the crate
//! is a stub and this does nothing.
//!
//! The build dependencies are Windows-only, so the code that uses them is compiled only when the
//! build itself runs on Windows (a build script is compiled for the machine that builds).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/setup.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("windows") {
        return;
    }
    #[cfg(windows)]
    windows_only();
}

#[cfg(windows)]
fn windows_only() {
    let icon = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/setup.ico");
    // Each program its own names (the UAC prompt names the host's by its description); the
    // version is the workspace's.
    for (bin, product) in [("remoteman-host-setup", "remoteman host"), ("remoteman-viewer-setup", "remoteman")] {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(icon.to_str().expect("icon path"));
        res.set("ProductName", product);
        res.set("FileDescription", &format!("{product} setup"));
        res.set("CompanyName", "remoteman");
        res.set("OriginalFilename", &format!("{bin}.exe"));
        res.set("InternalName", bin);
        res.set_manifest(MANIFEST);
        res.compile_for(bin).expect("embed the installer's icon");
    }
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
