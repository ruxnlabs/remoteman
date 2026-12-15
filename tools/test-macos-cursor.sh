#!/bin/bash
# Usage: tools/test-macos-cursor.sh
set -eu
cd "$(dirname "$0")/../apple"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
xcrun --sdk macosx swiftc Mac/{CursorGain,CursorQuality,CursorPrediction,CursorFeedback}.swift \
    Tests/cursor-prediction/main.swift -o "$tmp/cursor-prediction"
"$tmp/cursor-prediction"
