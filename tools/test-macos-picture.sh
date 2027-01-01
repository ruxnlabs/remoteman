#!/bin/sh
# Usage: tools/test-macos-picture.sh
# What of a decoded picture is picture, and that the renderer draws that and nothing of the
# encoder's padding. Needs Metal, but no window, no host and no core.
set -eu
cd "$(dirname "$0")/../apple"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
xcrun --sdk macosx swiftc Shared/VisiblePicture.swift Tests/visible-picture/main.swift -o "$tmp/visible-picture"
"$tmp/visible-picture"
xcrun --sdk macosx swiftc -framework MetalFX \
    Shared/Bitstream.swift Shared/VideoDecoder.swift Shared/VisiblePicture.swift Shared/Renderer.swift \
    Tests/padded-picture/main.swift -o "$tmp/padded-picture"
"$tmp/padded-picture"
