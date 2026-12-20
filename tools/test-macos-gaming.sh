#!/bin/sh
# Usage: tools/test-macos-gaming.sh
set -eu
cd "$(dirname "$0")/.."
work=$(mktemp -d "${TMPDIR:-/tmp}/remoteman-gaming.XXXXXX")
trap 'rm -rf "$work"' EXIT
xcrun --sdk macosx swiftc apple/Shared/GamingMode.swift apple/Mac/WindowFit.swift \
    apple/Tests/gaming-mode/main.swift -o "$work/gaming-mode"
"$work/gaming-mode"
