#!/bin/sh
# Archives remoteman for iPhone and iPad (com.xnixy.remoteman) for the App Store / TestFlight.
#
#   apple/package-ios.sh              archives to apple/build/release-ios/remoteman-<ver>-<build>.xcarchive
#   EXPORT=1 apple/package-ios.sh     also exports an App Store .ipa to apple/build/release-ios/ipa
#   UPLOAD=1 apple/package-ios.sh     uploads directly to App Store Connect via the account signed in to Xcode
#
# Run apple/build-core.sh first so apple/build/RemotemanCore.xcframework has the ios-arm64 slice.
# Raise CURRENT_PROJECT_VERSION (and MARKETING_VERSION for a new release) in apple/project.yml
# before each upload: App Store Connect refuses duplicate build numbers within the same version.
set -e
cd "$(dirname "$0")"

VERSION=$(awk -F'"' '/MARKETING_VERSION:/ {print $2; exit}' project.yml)
BUILD=$(awk -F'"' '/CURRENT_PROJECT_VERSION:/ {print $2; exit}' project.yml)
TEAM=$(awk '/DEVELOPMENT_TEAM:/ {print $2; exit}' project.yml)
OUT=build/release-ios
WORK=build/release-ios-work
ARCHIVE="$OUT/remoteman-$VERSION-$BUILD.xcarchive"

[ -d build/RemotemanCore.xcframework/ios-arm64 ] || {
    echo "run apple/build-core.sh first (missing ios-arm64 slice)" >&2
    exit 1
}

rm -rf "$OUT" "$WORK"
mkdir -p "$OUT" "$WORK"
xcodegen generate --quiet

log="$WORK/archive.log"
echo "Archiving Remoteman $VERSION ($BUILD) for iOS/iPadOS..."
xcodebuild archive \
    -project Remoteman.xcodeproj \
    -scheme Remoteman \
    -configuration Release \
    -destination 'generic/platform=iOS' \
    -archivePath "$ARCHIVE" \
    -derivedDataPath "$WORK/dd" \
    -allowProvisioningUpdates >"$log" 2>&1 \
    || { grep -E 'error:' "$log" | sort -u; tail -30 "$log"; exit 1; }

APP="$ARCHIVE/Products/Applications/remoteman.app"
BUNDLE_ID=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$APP/Info.plist")
[ "$BUNDLE_ID" = "com.xnixy.remoteman" ] || { echo "unexpected bundle ID: $BUNDLE_ID" >&2; exit 1; }
[ -f "$APP/PrivacyInfo.xcprivacy" ] || { echo "missing PrivacyInfo.xcprivacy in app bundle" >&2; exit 1; }
codesign --verify --strict --deep "$APP"
echo "Verified archive: $ARCHIVE ($BUNDLE_ID, PrivacyInfo.xcprivacy present)"

if [ "${UPLOAD:-0}" = 1 ] || [ "${EXPORT:-0}" = 1 ]; then
    DEST=$([ "${UPLOAD:-0}" = 1 ] && echo upload || echo export)
    cat >"$WORK/export.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>method</key><string>app-store-connect</string>
<key>destination</key><string>$DEST</string>
<key>signingStyle</key><string>automatic</string>
<key>teamID</key><string>$TEAM</string>
<key>uploadSymbols</key><true/>
</dict></plist>
EOF
    export_log="$WORK/export.log"
    echo "Running xcodebuild -exportArchive (destination=$DEST)..."
    xcodebuild -exportArchive \
        -archivePath "$ARCHIVE" \
        -exportOptionsPlist "$WORK/export.plist" \
        -exportPath "$OUT/ipa" \
        -allowProvisioningUpdates >"$export_log" 2>&1 \
        || { grep -E 'error:' "$export_log" | sort -u; tail -30 "$export_log"; exit 1; }
    if [ "$DEST" = upload ]; then
        echo "Uploaded remoteman $VERSION ($BUILD) to App Store Connect."
    else
        echo "Exported IPA to $OUT/ipa"
    fi
fi
