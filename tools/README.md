# Local macOS replay prototype tools

- `tools/test-macos-stats.sh` tests presentation ordering, the Metal card, and local input routing. Build its core with `apple/build-core.sh mac`.
- `tools/test-macos-media-loopback.sh` sends generated camera and microphone samples over local QUIC and checks the decoded output on the Mac. Build its core with `apple/build-core.sh mac`.
- `DEVELOPER_DIR=/Applications/Xcode-27.2.0.app/Contents/Developer tools/build-viewer-app.sh` builds and verifies the ad-hoc-signed Apple silicon viewer at `../viewer/Remoteman Viewer.app` for opening in Finder. Use the full Xcode developer directory when the command line tools are selected.
- Add `--dmg` to make `../viewer/remoteman-gpui-viewer-VERSION-BUILD-macos-arm64.dmg` with the app, an Applications shortcut, and a `.sha256` file. Run `shasum -a 256 -c FILE.dmg.sha256` from the directory containing both files.
- Add `--developer-id 'Developer ID Application: NAME (TEAMID)'` to sign with an identity in the local Keychain and enable hardened runtime. To submit the signed disk image to Apple and staple its ticket, also pass `--dmg --notarize PROFILE` with an existing `notarytool` Keychain profile. The checksum covers the final disk image.
- A disk image build also writes a versioned `.json` manifest containing the bundle identity, version, build, relative disk image name and checksum. To configure the viewer's update check, pass `--update-feed HTTPS_URL` for the manifest on an authorized release channel. The manifest's `dmg` path resolves alongside it. Output files stay local.
- `replay-results.py CAPTURES SWIFT_AB` verifies the window audits and regenerates the run and pooled CSVs. SWIFT_AB is the directory containing the reference drawable_results.py.
- `replay-controls.m` feeds the replay's own NSWindow four AppKit clicks for the pause, hide, show and resume check. Build it with `clang -fobjc-arc -dynamiclib -framework Cocoa tools/replay-controls.m -o ../replay-controls.dylib`. Launch only the replay with `DYLD_INSERT_LIBRARIES="$PWD/../replay-controls.dylib"`. Performance measurements use the regular executable without the test library.
- `live-check.swift` verifies the foreground GPUI live window for the saved computer named by `RM_TEST_COMPUTER`. Build with `swiftc tools/live-check.swift -o ../live-check`. `window` reports its window ID, `run-dialog` sends Windows+R using the saved keyboard mapping, `key CODE` sends a physical macOS key, and `move X Y` or `click X Y` uses fractions of the entire window after checking its owner at that point. `ocr FILE.png` reads selected labels from a window capture.
- `display-patch.swift` records WindowServer display timestamps and blue/white pixel counts for a small main-display rectangle. `swiftc -O -parse-as-library tools/display-patch.swift -o ../display-patch`. No frame images are written.
- `python3 tools/measure-live-click.py NEW_RUN_DIR` measures 40 clicks after the verified Run-dialog setup described in the handover. Build live-check and display-patch first. `python3 tools/read-live-click.py RUN_DIR` matches the input and frame CSVs into clicks.csv.
- `python3 tools/live-click-block.py gpui|swift NEW_RUN_DIR` compares the foreground viewers for `RM_TEST_COMPUTER` at 2232 × 1198 video pixels. It confirms the Run dialog, calibrates the text-field height, measures 20 clicks and closes the dialog. `RM_TEST_VIEWER=swift` selects the installed app in live-check. Build live-check again after changing its source.
- `python3 tools/compare-live-click.py A1 B1 B2 A2` summarizes four complete crossover blocks with matched format into vergleich.csv (A = GPUI, B = installed Swift viewer).

- Set `RM_TEST_VIEWER=viewer RM_TEST_PID=PID` for `live-check` to capture the new Viewer window, inspect all of its OCR text, or send guarded clicks and physical keys to that instance. Set `RM_TEST_WINDOW_TITLE` to target a specific window and use `key CODE cmd` for a Command shortcut. Use window captures without shadows (`screencapture -x -o -l ID ...`) when translating OCR coordinates to clicks.
- The C fixture in `crates/remoteman-core/tests/fakehost.c` also accepts `LISTEN STATE FRAME444.hevc FRAME420.hevc`. Supply two self-contained 640×360 HEVC 10-bit Annex-B keyframes. This mode approves the test pairing after five seconds, selects the requested chroma, and sends that picture at 30 Hz until stopped. On a second display request it sends a separate 4:2:0 stream and logs the requested geometry and input display. Use a loopback address and separate host/client state directories.

- With a streaming session in the foreground and the window toolbar set to slide in, run `python3 tools/check-viewer-hover.py PID`. The check reveals and dismisses all four menus in windowed and fullscreen mode, verifies native menu items via Accessibility, and restores the original window mode. It needs Accessibility and Screen Recording access for the test tools. Temporary images are deleted when it exits.

## Captured pointer on macOS

- `tools/test-macos-cursor.sh` runs the Mac viewer’s cursor prediction and feedback tests with synthetic input. No connection or mouse capture is needed.

## First decoded picture on macOS

From the repository root, build the client core and the probe with the macOS SDK from Xcode.

```sh
sh apple/build-core.sh mac
core=apple/build/RemotemanCore.xcframework/macos-arm64
xcrun swiftc -O -I "$core/Headers" "$core/libremoteman_core.a" \
    -framework Security -framework SystemConfiguration \
    apple/Shared/Bitstream.swift apple/Shared/VideoDecoder.swift \
    tools/first-picture.swift -o /tmp/first-picture
/tmp/first-picture HOST:PORT PAIRED_STATE only 1920 1080 60
```

Supply the endpoint and state directory of a previously paired client. Use `only` for a dedicated virtual desktop or `mirror` for the host's main display. The tool opens an attach-only session and requests 10-bit HEVC, preferring 4:4:4. It reports monotonic times from the connection call to QUIC readiness, the host hello, stream description, first complete video frame, first VideoToolbox output and first decoded output with broad contrast. The contrast frame number links its decode-input time to its output time.

A frame qualifies when the 1st-to-99th percentile range over an 80 × 45 grid of 10-bit luma samples reaches 64 codes. A placeholder can qualify and a low-contrast desktop can miss the threshold. This measures decoder output. Use a visible marker in the actual viewer when measuring presentation. The exit code is 0 for a qualifying picture, 1 for connection failure, or 2 if the stream closes or the eight-second observation ends without a qualifying picture.

## Text quality after a window switch

Use the synthetic [ClearType reference](fixtures/cleartype-reference.png) as both the target image and the expected pixels. Show it unscaled in the remote desktop, with one source pixel per displayed pixel. It contains a registration stripe and five text lines in four color groups. The tool scores absolute RGB channel error on the stripe and on the reference glyphs in 8-bit sRGB.

```sh
xcrun swiftc -O -parse-as-library tools/display-patch.swift -o /tmp/display-patch
ref=tools/fixtures/cleartype-reference.png
/tmp/display-patch --score "$ref" REGISTERED_CROP.png
/tmp/display-patch --text "$ref" X Y W H SECONDS > text.csv
python3 tools/read-live-text.py text.csv START_NS
```

The offline crop is 380 × 122 pixels. For live capture, specify its rectangle on the Mac main display in points. On a display at 1× use 380 × 122 points. Check registration against a stationary target. ScreenCaptureKit requests 240 samples per second and writes a timestamp and five errors for each complete display sample. An idle display can supply fewer samples.

Capture the previous scene first. Record the Mac host-clock time in nanoseconds immediately before triggering the switch and hold the target through the final sample. The analyzer uses the first sample at or beyond the default 1000 ms endpoint as its final check and reports missing coverage. The provisional limits are a mean absolute error of 32 for the marker and 5 for each glyph group. Output includes the first observed marker, the onset of a pass sustained through the final sample, its preceding failing sample or trigger, and the largest sampling gap. Options `--duration-ms`, `--marker-limit` and `--glyph-limit` adjust these criteria.

## Mac viewer

- `tools/test-macos-gaming.sh` checks live Gaming Mode transitions, decoder restoration and fullscreen exit fitting without starting the app or connecting to a host.

## What NVENC's split encoding costs the picture

The Windows host cuts a picture into strips for the card's encoder engines (`--split-encode`; the default is in `crates/remoteman-host-windows/src/encode.rs`). To measure what that costs:

1. On a Windows PC with an NVIDIA card, run the host's `split_quality` test with `REMOTEMAN_TEST_OUT` set to an empty directory (`cargo test --release -p remoteman-host-windows --bins split_quality -- --ignored --nocapture`). It encodes moving pictures at several bitrates with each split and writes the streams, the pictures that went into the encoder and `streams.tsv`. `crates/remoteman-host-windows/src/splittest.rs` lists its settings.
2. On a Mac with `dav1d` and `vmaf` (Homebrew's `dav1d` and `libvmaf`), build the HEVC decoder with `swiftc -O tools/hevc-to-yuv.swift -o hevc-to-yuv`, copy the directory over and run `python3 tools/split-quality.py DIR --hevc-decoder ./hevc-to-yuv`. It prints PSNR and VMAF for each stream and how many more bits each split needs for the same quality as the driver's own choice.

A 3840×2160 run of 90 pictures takes about 3 GB for each kind of picture.

## Windows virtual HID driver

- `tools/build-hid-x64.ps1 -VcBin HOSTX64_X64 -WdkC WDK_C -SdkC SDK_C -OutDir NEW_OUT` builds the unsigned x64 driver on Windows with MSVC. See [the package procedure](../windows/hid-driver/README.md#package-validation-and-signing).
- `tools/build-hid-x64.sh KIT_C NEW_OUT` cross-links a comparison build with LLVM and checks the CodeView symbols. `KIT_C` contains the merged Windows SDK and WDK headers and libraries.
- `tools/validate-hid-package.ps1 -InputDir INPUT -OutDir NEW -KitRoot WDK` runs the Windows package checks and creates the unsigned submission CAB. Pass `-ApiValidatorXml` with the x64 `UniversalDDIs.xml` to check the imported APIs as well.
- `tools/test-sign-hid.sh VALIDATED_PACKAGE_DIR NEW_TEST_DIR` signs separate SYS and CAT copies with a disposable test key. `tools/test-hid-membership.ps1 -PackageDir NEW_TEST_DIR` checks the two Windows catalog member digests. Both operations leave the system trust stores alone.
- `tools/verify-hid-signature.ps1 -PackageDir RETURNED_DIR -SubmittedDir ORIGINAL_DRIVER_DIR -SignTool SDK_SIGNTOOL_PATH` checks the Microsoft attestation return on Windows against the submitted build. The local test certificate must fail this check.

## DirectWire input worker, HID backend and lab tools

- The Windows host defaults to `SendInput`. Set `RM_INPUT_HID=desktop` for the unlocked console or `RM_INPUT_HID=lab` for a window with local authorization. See [the HID driver guide](../windows/hid-driver/README.md).
- Run `cargo test --release -p remoteman-host-windows --bin remoteman-host --example hid-lab --example hid-receiver` and `cargo test --release -p remoteman-core --test input_worker --test input_isolation` for offline regression tests (no live desktop required).
- Run `python3 -IB tools/read-hid-lab.py RUN.csv` and `python3 -IB tools/tests/test_read_hid_lab.py` for the HID lab analyzer and its offline tests.
- Run `python3 -IB tools/read-input-timing.py HOST.csv [APP.csv]` and `python3 -IB tools/tests/test_read_input_timing.py` for the Windows/Mac input timing analyzer and its offline tests.
