#!/bin/bash
# Usage: tools/test-macos-stats.sh (after apple/build-core.sh mac)
set -eu
cd "$(dirname "$0")/../apple"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
xcrun --sdk macosx swiftc -swift-version 6 Mac/PresentationDiagnostics.swift \
    Tests/presentation-diagnostics/main.swift -o "$tmp/presentation"
"$tmp/presentation"

core=build/RemotemanCore.xcframework/macos-arm64
if [[ ! -f "$core/libremoteman_core.a" ]]; then
    echo "Build the Mac core with apple/build-core.sh mac first." >&2
    exit 1
fi
# Shared viewer sources can also include per-frame timing and Mac cursor feedback.
extra=()
if grep -q REMOTEMAN_FRAME_TIMING project.yml; then extra+=(-D REMOTEMAN_FRAME_TIMING); fi
if [[ -f Mac/CursorPrediction.swift ]]; then
    extra+=(Mac/{CursorGain,CursorQuality,CursorPrediction,CursorFeedback,FastDesktopInput,RawHidMouse}.swift)
fi
xcrun --sdk macosx swiftc -swift-version 5 -whole-module-optimization -Onone -target arm64-apple-macosx14.0 \
    -D REMOTEMAN_METAL_STATS ${extra[@]+"${extra[@]}"} -I "$core/Headers" "$core/libremoteman_core.a" \
    -framework SystemConfiguration -framework Security -framework MetalFX \
    Shared/{Bitstream,Recording,VideoDecoder,VisiblePicture,Renderer,CoreClient,RelayConfig,ViewerSession,ViewerView,HIDKeys,CursorAlpha}.swift \
    Shared/{InputSettings,Sharing,Sound,Camera,Gamepads,GamingMode,PictureProfile,PictureSizeMigration,DeviceDisplay,ViewerText,ViewerMediaRoute}.swift \
    Mac/{ConnectionHistory,ConnectionValues,FastCard,MetalStats,PresentationDiagnostics,StatsAccessibility,StatsTexture}.swift \
    Tests/metal-stats/main.swift -o "$tmp/card"
CFFIXED_USER_HOME="$tmp" "$tmp/card"
