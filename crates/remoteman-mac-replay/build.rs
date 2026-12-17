use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // Match the native Apple viewer and the Rust core on macOS, even when
    // the Xcode SDK on the build machine is newer than the deployment target.
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let swift_target = format!("{arch}-apple-macosx14.0");
    let sources = [
        "../../apple/Shared/Bitstream.swift",
        "../../apple/Shared/Recording.swift",
        "../../apple/Shared/VideoDecoder.swift",
        "../../apple/Shared/Renderer.swift",
        "Replay.swift",
    ];
    for source in sources {
        println!("cargo:rerun-if-changed={source}");
    }
    let status = Command::new("xcrun")
        .args([
            "--sdk",
            "macosx",
            "swiftc",
            "-target",
            &swift_target,
            "-O",
            "-whole-module-optimization",
            "-D",
            "MAC_GPUI_REPLAY",
            "-emit-library",
            "-module-name",
            "Replay",
            "-Xlinker",
            "-install_name",
            "-Xlinker",
            "@rpath/libReplay.dylib",
        ])
        .args(sources)
        .arg("-o")
        .arg(output.join("libReplay.dylib"))
        .status()
        .expect("run Xcode's Swift compiler");
    assert!(status.success(), "Swift replay build failed");
    if env::var_os("CARGO_FEATURE_LIVE").is_some() {
        let apple = PathBuf::from("../../apple");
        let core = apple.join("build/RemotemanCore.xcframework/macos-arm64");
        let archive = core.join("libremoteman_core.a");
        assert!(archive.exists(), "run apple/build-core.sh mac first");
        println!("cargo:rerun-if-changed={}", core.display());
        let mut swift = Command::new("xcrun");
        swift
            .args([
                "--sdk",
                "macosx",
                "swiftc",
                "-target",
                &swift_target,
                "-O",
                "-whole-module-optimization",
                "-emit-library",
                "-module-name",
                "RemotemanLive",
                "-D",
                "REMOTEMAN_GPUI",
                "-Xlinker",
                "-install_name",
                "-Xlinker",
                "@rpath/libRemotemanLive.dylib",
                "-framework",
                "SystemConfiguration",
                "-framework",
                "Security",
                "-I",
            ])
            .arg(core.join("Headers"))
            .arg(archive);
        for name in [
            "Bitstream",
            "Recording",
            "Renderer",
            "VideoDecoder",
            "CoreClient",
            "ViewerSession",
            "ViewerText",
            "ViewerMediaRoute",
            "ViewerView",
            "HIDKeys",
            "InputSettings",
            "Sharing",
            "Sound",
            "Camera",
            "Gamepads",
            "PictureProfile",
            "PictureSizeMigration",
            "DeviceDisplay",
            "Gate",
            "Nearby",
        ] {
            let path = apple.join("Shared").join(format!("{name}.swift"));
            println!("cargo:rerun-if-changed={}", path.display());
            swift.arg(path);
        }
        for source in [
            "../../apple/Mac/AbsoluteCursor.swift",
            "../../apple/Mac/ComputerStore.swift",
            "../../apple/Mac/CursorFeedback.swift",
            "../../apple/Mac/CursorGain.swift",
            "../../apple/Mac/CursorPrediction.swift",
            "../../apple/Mac/CursorQuality.swift",
            "../../apple/Mac/FastDesktopInput.swift",
            "../../apple/Mac/SystemKeys.swift",
            "../../apple/Mac/Kit.swift",
            "../../apple/Mac/SessionCapsule.swift",
            "Live.swift",
            "ViewerWindows.swift",
            "LauncherChrome.swift",
            "FileSending.swift",
            "HostUnlock.swift",
            "SessionKeyboard.swift",
            "Settings.swift",
            "Library.swift",
            "../../apple/Mac/UpdateCheck.swift",
            "ReleaseFeed.swift",
            "SecondDisplay.swift",
        ] {
            println!("cargo:rerun-if-changed={source}");
            swift.arg(source);
        }
        assert!(
            swift
                .arg("-o")
                .arg(output.join("libRemotemanLive.dylib"))
                .status()
                .expect("build native live viewer")
                .success()
        );
    }
    println!("cargo:rustc-link-search=native={}", output.display());
    println!("cargo:rustc-link-lib=dylib=Replay");
    // A standalone distribution keeps its library beside the program.
    println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", output.display());
}
