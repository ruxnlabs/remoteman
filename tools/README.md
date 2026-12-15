# Local macOS replay prototype tools

- `stage-cursor-test [--mirror] SAVED_WINDOWS_COMPUTER TEST_FILE` sends one file for an authorized cursor test using an existing pairing. Use it only when the viewer is disconnected. The temporary session uses the saved display placement by default. Use `--mirror` to request the existing desktop for the transfer without attaching a virtual display. Build `tools/stage-cursor-test.swift` with the live viewer's Swift sources and core as for the cursor feedback test, using `-parse-as-library`. Deployment is separate.

- `tools/test-macos-media-loopback.sh` sends generated camera and microphone samples over local QUIC and checks the decoded output on the Mac. Build its core with `apple/build-core.sh mac`.
- `DEVELOPER_DIR=/Applications/Xcode-27.2.0.app/Contents/Developer tools/build-viewer-app.sh` builds and verifies the ad-hoc-signed Apple silicon viewer at `../viewer/Remoteman Viewer.app` for opening in Finder. Use the full Xcode developer directory when the command line tools are selected.
- Set `RM_VIEWER_OUTPUT="$PWD/target/wave10"` for an isolated test build. This also redirects disk images and manifests.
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
- `python3 tools/compare-cursor-routes.py SESSION.log > routes.csv` reads one completed `RM_CURSOR_ABBA=1` capture. Alternatively supply four individual logs in A1 B1 B2 A2 order (A = main, B = direct). Warnings on stderr flag missing video groups, timings below 100 samples and shown clicks below 20.
- `python3 -IB tools/compare-cursor-routes.py --direct SESSION.log > direct.csv` checks one continuous [direct capture](../docs/PROTOCOL.md#continuous-direct-cursor-test-on-macos) and reports presentation gaps, waits and corrections. Use `--seconds` for the longest active gap per second or `--clicks` for the paired click distances and timing. Retain the capture line and all cursor and raw-batch diagnostics. `live-check mark` prints a local monotonic timestamp without accessing the viewer or sending input.
- If focus was lost and the mouse was captured again on the same connection, add `--recaptured` before `--direct`, `--seconds` or `--clicks`. All capture starts must use the direct profile and precede a single report. Percentiles and counters apply to the entire connection. Only individual timestamped rows can be assigned to a shorter interval.

- Set `RM_TEST_VIEWER=viewer RM_TEST_PID=PID` for `live-check` to capture the new Viewer window, inspect all of its OCR text, or send guarded clicks and physical keys to that instance. Set `RM_TEST_WINDOW_TITLE` to target a specific window and use `key CODE cmd` for a Command shortcut. Use window captures without shadows (`screencapture -x -o -l ID ...`) when translating OCR coordinates to clicks.
- The C fixture in `crates/remoteman-core/tests/fakehost.c` also accepts `LISTEN STATE FRAME444.hevc FRAME420.hevc`. Supply two self-contained 640×360 HEVC 10-bit Annex-B keyframes. This mode approves the test pairing after five seconds, selects the requested chroma, and sends that picture at 30 Hz until stopped. On a second display request it sends a separate 4:2:0 stream and logs the requested geometry and input display. Use a loopback address and separate host/client state directories.

- With a streaming session in the foreground and the window toolbar set to slide in, run `python3 tools/check-viewer-hover.py PID`. The check reveals and dismisses all four menus in windowed and fullscreen mode, verifies native menu items via Accessibility, and restores the original window mode. It needs Accessibility and Screen Recording access for the test tools. Temporary images are deleted when it exits.

- Run `tools/test-macos-stats.sh` after building the Mac core with full Xcode selected. It checks presentation timing, the live Metal card and its SwiftUI fallback without a host. Add `--present` to verify actual drawable presentations, simulated captured clicks and drags, and pointer timing in a short, nonactivating test panel. Add `--measure` to time 50 warm card refreshes per view including texture upload, with synthetic data and no window. Set RM_CARD_OUTPUT to an existing empty directory to save the example cards as PNGs.

## Windows input timing

- For one controlled connection use a new absolute host CSV path in `RM_INPUT_TIMING` and a decimal `RM_INPUT_RUN` from 1 to 255. Set both before starting the Windows host. The host writes at disconnect. Relative and absolute movement, mouse buttons and physical keys are recorded by class without their values. No clock or markers are enabled by default.
- The Windows experiments are independent. `RM_INPUT_WORKER=1` routes input through a bounded, serial worker for the connection. `RM_INPUT_DESKTOP_FAST=1` checks the current thread's input desktop before using the full selection routine. Both are off by default. Keep the same host binary and change one variable at a time.
- Host CSV v2 adds `worker` (0 or 1) and `desk_path`. The latter records `full` for standard selection, `fast` for a confirmed current desktop, `fallback` for an inconclusive check followed by full selection and `none` for a skipped input. The reader accepts v1 and v2 hosts with the original v1 receiver. Reports for v2 include per-path counts and times, plus `dequeued_to_desk` for work between queue pickup and desktop selection. The `desktop` field still reports success.
- For a paired measurement also set `RM_INPUT_TAG=1` on that host and run `input-receiver.exe 117 C:\Test\app-117.csv 90` on the same Windows desktop with the same run number (117 here). Build with `cargo build --release -p remoteman-host-windows --example input-receiver` on Windows. The example only observes its own tagged messages. Keep the pointer over its client area and close the window normally. Use a fresh number and paths for each run.
- `python3 -IB tools/read-input-timing.py HOST.csv [APP.csv] > timing.json` reports local QPC intervals in microseconds. Only combine captures from the same run on the same Windows boot. The host reports the winning copy after ordering. `recv` is the QUIC read completing that copy. `seq=0` means unnumbered. A fractional delta can advance the stream without a Windows call. `send_input` covers the API itself. `queued_to_send_end` includes the handler queue and desktop selection. The separate window timestamps can precede the API's return. Check their coverage and duplicate/missing IDs before interpreting percentiles. Neither CSV measures game rendering or Mac presentation.
- Run `python3 -IB tools/tests/test_read_input_timing.py` for the reader and `RM_CURSOR_PREDICT=1 RM_INPUT_PREVIEW=0 cargo test --release -p remoteman-core --test input_latency -- input_timestamps` for the simulated handler and ordered QUIC delivery. That combination still negotiates ordered copies via cursor motion feedback.
- Run `RM_CURSOR_PREDICT=1 RM_CURSOR_CLICK=1 RM_CURSOR_PROBE=1 cargo test --release -p remoteman-core --test input_isolation --test input_worker` to exercise both consumers over loopback, including resize barriers, ordered clicks, teardown and overflow. No desktop is required.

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
