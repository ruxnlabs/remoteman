#!/bin/sh
# Build the Rust client core for the Apple targets and wrap it as an XCFramework that Swift
# imports as `RemotemanCore`. Run from anywhere; output is apple/build/RemotemanCore.xcframework.
#   apple/build-core.sh            macOS, iOS and the iOS simulator
#   apple/build-core.sh mac        macOS core only (for tools / tests)
#   apple/build-core.sh viewer     the Mac viewer's library: the core with its GPUI window
#                                  (crates/remoteman-viewer-mac), as build/RemotemanViewerCore.xcframework
#   apple/build-core.sh host       the Mac host's library: the core with the host's window
#                                  (crates/remoteman-host-mac), as build/RemotemanHostCore.xcframework
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET=14.0
export IPHONEOS_DEPLOYMENT_TARGET=17.0

crate=remoteman-core
lib=libremoteman_core.a
out=apple/build/RemotemanCore.xcframework
case "${1:-all}" in
    mac) targets="aarch64-apple-darwin" ;;
    viewer)
        targets="aarch64-apple-darwin"
        crate=remoteman-viewer-mac
        lib=libremoteman_viewer_mac.a
        out=apple/build/RemotemanViewerCore.xcframework
        ;;
    host)
        targets="aarch64-apple-darwin"
        crate=remoteman-host-mac
        lib=libremoteman_host_mac.a
        out=apple/build/RemotemanHostCore.xcframework
        ;;
    *) targets="aarch64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim" ;;
esac

mkdir -p apple/build
stage=$(mktemp -d apple/build/.core.XXXXXX)
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
headers="$stage/headers"
mkdir -p "$headers"
cp crates/remoteman-core/include/remoteman_core.h "$headers/"
window=""
if [ "$crate" = remoteman-host-mac ]; then
    cp crates/remoteman-host-mac/include/remoteman_host_window.h "$headers/"
    window='    header "remoteman_host_window.h"'
elif [ "$crate" = remoteman-viewer-mac ]; then
    cp crates/remoteman-viewer-mac/include/remoteman_viewer_window.h "$headers/"
    window='    header "remoteman_viewer_window.h"'
fi
# The same module either way: the Swift sources import RemotemanCore.
cat > "$headers/module.modulemap" <<EOF
module RemotemanCore {
    header "remoteman_core.h"
$window
    export *
}
EOF

args=""
for t in $targets; do
    cargo build --release -p "$crate" --target "$t"
    args="$args -library target/$t/release/$lib -headers $headers"
done
# shellcheck disable=SC2086
xcodebuild -create-xcframework $args -output "$stage/$(basename "$out")"

# Keep a complete framework available to simultaneous Swift builds and readers.
xcrun swift - "$stage/$(basename "$out")" "$out" <<'SWIFT'
import Darwin
let source = CommandLine.arguments[1], destination = CommandLine.arguments[2]
if renamex_np(source, destination, UInt32(RENAME_EXCL)) != 0 {
    guard errno == EEXIST, renamex_np(source, destination, UInt32(RENAME_SWAP)) == 0 else {
        perror("publish the XCFramework")
        exit(1)
    }
}
SWIFT
