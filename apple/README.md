# remoteman for Apple devices

The viewer for macOS and for iPad/iPhone: one set of Swift sources in `Shared/` on the Rust client core.

## Build

Needs Xcode, XcodeGen and Rust with the targets `aarch64-apple-darwin`, `aarch64-apple-ios` and `aarch64-apple-ios-sim`.

```sh
./build-core.sh        # the core as build/RemotemanCore.xcframework (iOS, iOS sim, macOS)
./build-core.sh viewer # the Mac viewer's: the core with its GPUI window (crates/remoteman-viewer-mac), as build/RemotemanViewerCore.xcframework
./build-core.sh host   # the host's: the core with its window (crates/remoteman-host-mac), as build/RemotemanHostCore.xcframework
xcodegen generate
xcodebuild -project Remoteman.xcodeproj -scheme RemotemanMac -derivedDataPath build/dd build
xcodebuild -project Remoteman.xcodeproj -scheme Remoteman -destination generic/platform=iOS \
    -derivedDataPath build/dd -allowProvisioningUpdates build
```

The macOS app lands in `build/dd/Build/Products/Debug/remoteman.app`.

## Test camera and microphone forwarding

Run these commands from the repository root on an Apple silicon Mac with full Xcode
selected and the Rust target `aarch64-apple-darwin` installed.

```sh
apple/build-core.sh mac
tools/test-macos-media-loopback.sh
```

The test pairs a viewer and host using temporary identities and an ephemeral loopback
port. It checks a generated 44.1 kHz tone after resampling, Opus transport and decoding,
and reads numbered cells from decoded H.264 pictures, including a requested keyframe.
It also checks the independent media switches and late samples after capture stops.
Capture and virtual driver output are in memory, so the test needs no camera,
microphone, installed drivers, or existing pairings.

## Run unattended

The app takes arguments, so it can be driven from a shell and checked without looking at it:

```sh
APP=build/dd/Build/Products/Debug/remoteman.app/Contents/MacOS/remoteman
$APP --host blackbox:7791 --pair yes --seconds 8 --snapshot /tmp/shot.png   # first connection to a host
$APP --play recording.rmrec --seconds 4 --snapshot /tmp/shot.png            # a recorded stream
```

It prints the stats overlay once a second, saves what the shader drew, leaves the host cleanly and quits. Every option takes a value (`--pair yes`), because AppKit also reads the arguments.

## Time the decoder

```sh
swiftc -O Shared/Bitstream.swift Shared/VideoDecoder.swift Shared/VisiblePicture.swift Shared/Recording.swift Shared/Bench.swift \
    Tools/rmbench/main.swift -o build/rmbench
build/rmbench recording.rmrec ...        # fed at the stream's rate; --flat-out for as fast as it goes
```

## What is where

| File | Job |
|---|---|
| `Shared/CoreClient.swift` | The Rust core's C interface behind a Swift class. |
| `Shared/VideoDecoder.swift`, `Bitstream.swift` | VideoToolbox, hardware only: HEVC Annex-B and AV1 OBUs to 10-bit pixel buffers. |
| `Shared/Renderer.swift` | Metal: the pixel buffer's planes as textures, BT.709 to RGB, newest frame at each refresh. |
| `Shared/VisiblePicture.swift` | What of a decoded picture is picture (an AV1 encoder may pad it, and only the agreed size says so), and where it sits in the view. |
| `Shared/ViewerView.swift`, `HIDKeys.swift` | The view and its input: mouse and keyboard on macOS, touches and hardware keyboard on iOS. |
| `Shared/ViewerSession.swift` | One session: source, decoder, renderer, stats. |
| `Shared/AppUI.swift` | The SwiftUI app, the connect form, the overlay, the launch arguments. |
| `Shared/Recording.swift`, `Bench.swift`, `Tools/rmbench` | Recorded streams and decode timing. |
