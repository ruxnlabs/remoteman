// Compiles the conversion shaders to SPIR-V (needs glslc, from shaderc).
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    for (src, dst) in [
        ("shaders/convert.comp", "convert.spv"),
        ("shaders/convert_nv12.comp", "convert_nv12.spv"),
    ] {
        println!("cargo:rerun-if-changed={src}");
        let out = out_dir.join(dst);
        let ok = Command::new("glslc")
            .args([src, "-O", "-o"])
            .arg(&out)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(ok, "glslc failed on {src} (is shaderc installed?)");
    }
}
