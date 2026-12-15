#!/bin/sh
# Usage: [RM_VIEWER_OUTPUT=DIR] tools/build-viewer-app.sh [--dmg] [--developer-id IDENTITY] [--notarize KEYCHAIN_PROFILE] [--update-feed HTTPS_URL]
# Builds the local arm64 Viewer app with the selected Xcode.
set -eu
cd "$(dirname "$0")/.."

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

make_dmg=false
identity=
notary_profile=
update_feed=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --dmg) make_dmg=true ;;
        --developer-id)
            [ "$#" -ge 2 ] && [ -n "$2" ] && [ "${2#-}" = "$2" ] || fail 'Specify a Developer ID Application identity.'
            identity=$2
            shift
            ;;
        --notarize)
            [ "$#" -ge 2 ] && [ -n "$2" ] && [ "${2#-}" = "$2" ] || fail 'Specify a notarytool Keychain profile.'
            notary_profile=$2
            shift
            ;;
        --update-feed)
            [ "$#" -ge 2 ] || fail 'Specify the HTTPS URL of the update manifest.'
            case "$2" in
                *[[:space:][:cntrl:]]*|*\#*) fail 'Specify a valid HTTPS URL for the update manifest.' ;;
                https://?*) ;;
                *) fail 'Specify the HTTPS URL of the update manifest.' ;;
            esac
            authority=${2#https://}
            authority=${authority%%[/?]*}
            case "$authority" in
                ''|*@*) fail 'Specify an HTTPS URL with a host and no credentials.' ;;
            esac
            update_feed=$2
            shift
            ;;
        --help|-h)
            printf '%s\n' 'Usage: [RM_VIEWER_OUTPUT=DIR] tools/build-viewer-app.sh [--dmg] [--developer-id IDENTITY] [--notarize KEYCHAIN_PROFILE] [--update-feed HTTPS_URL]'
            exit 0
            ;;
        *) fail "Unknown option: $1" ;;
    esac
    shift
done
if [ -n "$notary_profile" ]; then
    [ "$make_dmg" = true ] && [ -n "$identity" ] || fail 'Notarization requires --dmg and --developer-id.'
fi

[ "$(uname -sm)" = 'Darwin arm64' ] || fail 'Build the Viewer in an Apple silicon macOS shell.'
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$PWD/target"
developer_dir=${DEVELOPER_DIR:-$(xcode-select -p)}
[ -x "$developer_dir/usr/bin/xcodebuild" ] || fail 'Set DEVELOPER_DIR to a full Xcode developer directory.'

app_name='Remoteman Viewer.app'
output="${RM_VIEWER_OUTPUT:-$PWD/../viewer}"
app="$output/$app_name"
mkdir -p "$output"
stage=$(mktemp -d "$output/.build-viewer.XXXXXX")
backup="$stage/previous/$app_name"
cleanup() {
    if [ -e "$backup" ] && [ ! -e "$app" ]; then
        mv "$backup" "$output/" || return
    fi
    rm -rf "$stage"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

sh apple/build-core.sh mac
cargo build --locked --release \
    -p remoteman-mac-replay --features live --bin remoteman-mac-live

rpaths() {
    otool -l "$1" | awk '
        $1 == "cmd" { is_rpath = $2 == "LC_RPATH" }
        is_rpath && $1 == "path" {
            sub(/^[[:space:]]*path /, "")
            sub(/ \(offset [0-9]+\)$/, "")
            print
        }'
}

binary="$CARGO_TARGET_DIR/release/remoteman-mac-live"
# The unbundled binary records the exact Cargo build-script output directory.
swift_out=$(rpaths "$binary" | awk '/^\/.*\/build\/remoteman-mac-replay[-\/].*\/out$/')
[ -f "$swift_out/libRemotemanLive.dylib" ] || fail 'Cannot locate the linked Swift libraries.'

staged_app="$stage/$app_name"
contents="$staged_app/Contents"
frameworks="$contents/Frameworks"
executable="$contents/MacOS/remoteman-mac-live"
plist="$contents/Info.plist"
mkdir -p "$contents/MacOS" "$frameworks"
install -m 755 "$binary" "$executable"
install -m 755 "$swift_out/libRemotemanLive.dylib" "$swift_out/libReplay.dylib" "$frameworks/"
install -m 644 crates/remoteman-mac-replay/Live-Info.plist "$plist"
package_id=$(cargo pkgid --locked -p remoteman-mac-replay)
version=${package_id##*#}
plutil -replace CFBundleShortVersionString -string "${version##*@}" "$plist"
install_name_tool -rpath "$swift_out" '@executable_path/../Frameworks' "$executable"

for localization in crates/remoteman-mac-replay/Resources/*.lproj; do
    mkdir -p "$contents/Resources/${localization##*/}"
    install -m 644 "$localization/InfoPlist.strings" "$contents/Resources/${localization##*/}/InfoPlist.strings"
done

icons=apple/Support/Assets.xcassets/AppIcon.appiconset
if [ -d "$icons" ]; then
    iconset="$stage/AppIcon.iconset"
    mkdir -p "$iconset" "$contents/Resources"
    for size in 16 32 128 256 512; do
        cp "$icons/mac-$size@1x.png" "$iconset/icon_${size}x${size}.png"
        cp "$icons/mac-$size@2x.png" "$iconset/icon_${size}x${size}@2x.png"
    done
    iconutil -c icns -o "$contents/Resources/AppIcon.icns" "$iconset"
    plutil -insert CFBundleIconFile -string AppIcon.icns "$plist"
fi

for image in "$executable" "$frameworks/"*.dylib; do
    [ "$(lipo -archs "$image")" = arm64 ] || fail "Expected arm64 Mach-O at $image"
    otool -L "$image" > "$stage/dependencies"
    awk 'NR > 1 && $1 !~ /^\/(System\/Library|usr\/lib)\// &&
        $1 != "@rpath/libRemotemanLive.dylib" && $1 != "@rpath/libReplay.dylib" {
            print "Unexpected dependency " $1; failed = 1
        } END { exit failed }' "$stage/dependencies"
    rpaths "$image" | awk '$0 != "@executable_path" && $0 != "@executable_path/../Frameworks" && $0 != "/usr/lib/swift" {
        print "Unexpected runpath " $0; failed = 1
    } END { exit failed }'
    xcrun vtool -show-build "$image" >> "$stage/platforms"
done

minimum_version=$(awk '$1 == "minos" {
    split($2, component, ".")
    number = component[1] * 1000000 + component[2] * 1000 + component[3]
    if (number > maximum) { maximum = number; version = $2 }
} END { if (!maximum) exit 1; print version }' "$stage/platforms")
plutil -insert LSMinimumSystemVersion -string "$minimum_version" "$plist"
if [ -n "$update_feed" ]; then
    plutil -insert RemotemanUpdateFeedURL -string "$update_feed" "$plist"
fi
plutil -lint "$plist"

if [ -n "$identity" ]; then
    for library in "$frameworks/"*.dylib; do
        codesign --force --sign "$identity" --timestamp --options runtime "$library"
    done
    codesign --force --sign "$identity" --timestamp --options runtime \
        --entitlements apple/Support/Mac.entitlements "$staged_app"
    requirement='anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists'
    codesign --verify --strict --deep --test-requirement "$requirement" "$staged_app"
else
    for library in "$frameworks/"*.dylib; do
        codesign --force --sign - "$library"
    done
    codesign --force --sign - "$staged_app"
    codesign --verify --strict --deep "$staged_app"
fi

if [ "$make_dmg" = true ]; then
    bundle_id=$(plutil -extract CFBundleIdentifier raw "$plist")
    version=$(plutil -extract CFBundleShortVersionString raw "$plist")
    build=$(plutil -extract CFBundleVersion raw "$plist")
    dmg="remoteman-gpui-viewer-$version-$build-macos-arm64.dmg"
    manifest="${dmg%.dmg}.json"
    payload="$stage/disk-image"
    mkdir "$payload"
    ditto "$staged_app" "$payload/$app_name"
    ln -s /Applications "$payload/Applications"
    hdiutil create -quiet -volname 'Remoteman Viewer' -srcfolder "$payload" \
        -fs APFS -format ULFO "$stage/$dmg"
    if [ -n "$identity" ]; then
        codesign --sign "$identity" --timestamp --identifier "$bundle_id.dmg" "$stage/$dmg"
        codesign --verify --strict --test-requirement "$requirement" "$stage/$dmg"
    fi
    if [ -n "$notary_profile" ]; then
        result="$stage/notary-result.plist"
        xcrun notarytool submit "$stage/$dmg" --keychain-profile "$notary_profile" \
            --wait --output-format plist > "$result" || { cat "$result" >&2; fail 'Notary submission failed.'; }
        cat "$result"
        [ "$(plutil -extract status raw "$result")" = Accepted ] || fail 'Apple did not accept the disk image.'
        for notarized in "$stage/$dmg" "$staged_app"; do
            xcrun stapler staple "$notarized"
            xcrun stapler validate "$notarized"
        done
        codesign --verify --strict --deep --test-requirement "$requirement" "$staged_app"
    fi
    hdiutil verify "$stage/$dmg"
    (cd "$stage" && shasum -a 256 "$dmg" > "$dmg.sha256")
    digest=$(awk 'NR == 1 { print $1 }' "$stage/$dmg.sha256")
    plutil -create xml1 "$stage/$manifest"
    plutil -insert schema -integer 1 "$stage/$manifest"
    plutil -insert bundle_id -string "$bundle_id" "$stage/$manifest"
    plutil -insert version -string "$version" "$stage/$manifest"
    plutil -insert build -string "$build" "$stage/$manifest"
    plutil -insert dmg -string "$dmg" "$stage/$manifest"
    plutil -insert sha256 -string "$digest" "$stage/$manifest"
    plutil -convert json "$stage/$manifest"
fi

if [ -e "$app" ]; then
    mkdir "$stage/previous"
    mv "$app" "$backup"
fi
mv "$staged_app" "$output/"
printf '%s\n' "$app"
if [ "$make_dmg" = true ]; then
    mv -f "$stage/$dmg" "$stage/$dmg.sha256" "$stage/$manifest" "$output/"
    printf '%s\n' "$output/$dmg" "$output/$dmg.sha256" "$output/$manifest"
fi
