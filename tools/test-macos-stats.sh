#!/bin/bash
# Usage: tools/test-macos-stats.sh [--present] [--measure] after apple/build-core.sh mac
set -eu
cd "$(dirname "$0")/../crates/remoteman-mac-replay"
core=../../apple/build/RemotemanCore.xcframework/macos-arm64
tests=../../apple/Tests
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
xcrun --sdk macosx swiftc -O PresentationDiagnostics.swift "$tests/presentation-diagnostics/main.swift" -o "$tmp/timing"
"$tmp/timing"
# Use the same source lists as the live dylib, without invoking the GPUI launcher.
sources=()
while IFS= read -r name; do
    sources+=("../../apple/Shared/$name.swift")
done < <(sed -n '/for name in \[/,/^        \] {/s/^            "\([^"]*\)",$/\1/p' build.rs)
while IFS= read -r source; do
    sources+=("$source")
done < <(sed -n '/for source in \[/,/^        \] {/s/^            "\([^"]*\.swift\)",$/\1/p' build.rs)
xcrun --sdk macosx swiftc -O -whole-module-optimization -target arm64-apple-macosx14.0 -D REMOTEMAN_GPUI -module-name MetalStatsTest \
    -framework SystemConfiguration -framework Security -I "$core/Headers" "$core/libremoteman_core.a" \
    "${sources[@]}" "$tests/metal-stats/main.swift" -o "$tmp/stats"
export CFFIXED_USER_HOME="$tmp"
"$tmp/stats" -disableMetalStats YES
"$tmp/stats" -disableMetalStats NO "$@"
