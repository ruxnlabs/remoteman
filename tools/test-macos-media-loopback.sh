#!/bin/bash
# Usage: tools/test-macos-media-loopback.sh (after apple/build-core.sh mac)
set -eu
cd "$(dirname "$0")/../apple"
core=build/RemotemanCore.xcframework/macos-arm64
if [[ ! -f "$core/libremoteman_core.a" ]]; then
    echo "Build the Mac core with apple/build-core.sh mac first." >&2
    exit 1
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
xcrun --sdk macosx swiftc -framework MetalFX Shared/{Bitstream,VideoDecoder,VisiblePicture,Renderer}.swift Tests/frame-latency/main.swift -o "$tmp/frame-latency"
"$tmp/frame-latency"
xcrun --sdk macosx swiftc -I "$core/Headers" "$core/libremoteman_core.a" \
    -framework SystemConfiguration -framework Security -framework MetalFX \
    Mac/{CursorGain,CursorQuality,CursorPrediction,CursorFeedback,FastDesktopInput,RawHidMouse}.swift \
    Shared/{Bitstream,Recording,VideoDecoder,VisiblePicture,Renderer,CoreClient,RelayConfig,ViewerSession,ViewerView,HIDKeys,CursorAlpha}.swift \
    Shared/{InputSettings,Sharing,Sound,Camera,Gamepads,GamingMode,PictureProfile,PictureSizeMigration,DeviceDisplay,ViewerText,ViewerMediaRoute}.swift \
    Host/{HostCamera,HostMicrophone}.swift Tests/media-loopback/*.swift -o "$tmp/loopback"
CFFIXED_USER_HOME="$tmp" "$tmp/loopback" "$tmp"
