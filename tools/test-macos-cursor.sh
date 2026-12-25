#!/bin/bash
# Usage: tools/test-macos-cursor.sh
set -eu
cd "$(dirname "$0")/../apple"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
xcrun --sdk macosx swiftc Mac/{CursorGain,CursorQuality,CursorPrediction,CursorFeedback}.swift \
    Tests/cursor-prediction/main.swift -o "$tmp/cursor-prediction"
"$tmp/cursor-prediction"
xcrun --sdk macosx swiftc Shared/HIDKeys.swift \
    Mac/{CursorGain,CursorQuality,CursorPrediction,CursorFeedback,FastDesktopInput}.swift \
    Tests/cursor-fast-input/main.swift -o "$tmp/cursor-fast-input"
"$tmp/cursor-fast-input"
xcrun --sdk macosx swiftc Mac/AbsoluteCursor.swift \
    Tests/cursor-absolute/main.swift -o "$tmp/cursor-absolute"
"$tmp/cursor-absolute"
xcrun --sdk macosx swiftc -framework IOKit \
    Mac/RawHidMouse.swift Shared/CursorAlpha.swift \
    Tests/raw-hid-mouse/main.swift -o "$tmp/raw-hid-mouse"
"$tmp/raw-hid-mouse"
