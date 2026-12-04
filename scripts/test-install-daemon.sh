#!/bin/sh
# The whole-computer install's layout, laid out under a folder (RM_DESTDIR): no root, nothing
# else touched. The payload's lib/ is made 700 with a folder inside it, as an AppImage
# extracted with --appimage-extract leaves it. Passes if the agent, which runs as the session's
# user, could read every library and folder that was copied, and if the AppImage's version and
# the AppImage itself are kept beside the programs (and none is left behind by an install
# without them).
set -eu
root=$(dirname "$(dirname "$(readlink -f "$0")")")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/payload/lib/dri" "$tmp/dest"
printf '#!/bin/sh\n' >"$tmp/payload/remotemand"
printf '#!/bin/sh\n' >"$tmp/payload/remoteman-agent"
chmod 755 "$tmp/payload/remotemand" "$tmp/payload/remoteman-agent"
echo 0.9.1 >"$tmp/payload/version"
echo library >"$tmp/payload/lib/libavcodec.so.62"
echo library >"$tmp/payload/lib/dri/inside.so"
chmod 600 "$tmp/payload/lib/libavcodec.so.62"
chmod 644 "$tmp/payload/lib/dri/inside.so"
chmod 700 "$tmp/payload/lib/dri" "$tmp/payload/lib"
RM_PAYLOAD="$tmp/payload" RM_UNITS="$root/packaging/systemd" RM_DESTDIR="$tmp/dest" sh "$root/scripts/install-daemon.sh" install >/dev/null
lib="$tmp/dest/usr/local/lib/remoteman/lib"
bad=$(find "$lib" \( -type d ! -perm -o=rx \) -o \( -type f ! -perm -o=r \))
[ -f "$lib/dri/inside.so" ] || { echo "FAIL: lib/ was not copied"; exit 1; }
if [ -n "$bad" ]; then
    echo "FAIL: others can't read:"
    echo "$bad" | sed "s|^$tmp/dest||"
    exit 1
fi
[ "$(cat "$tmp/dest/usr/local/lib/remoteman/version")" = 0.9.1 ] || { echo "FAIL: the version was not kept"; exit 1; }
[ ! -e "$tmp/dest/usr/local/lib/remoteman/remoteman-host.AppImage" ] || { echo "FAIL: an AppImage was put in place without one"; exit 1; }
# From an AppImage: it goes beside the programs, runnable by everyone.
printf 'appimage 0.9.2\n' >"$tmp/host.AppImage"
echo 0.9.2 >"$tmp/payload/version"
RM_APPIMAGE="$tmp/host.AppImage" RM_PAYLOAD="$tmp/payload" RM_UNITS="$root/packaging/systemd" RM_DESTDIR="$tmp/dest" sh "$root/scripts/install-daemon.sh" install >/dev/null
copy="$tmp/dest/usr/local/lib/remoteman/remoteman-host.AppImage"
cmp -s "$tmp/host.AppImage" "$copy" && [ -x "$copy" ] && [ "$(stat -c %a "$copy")" = 755 ] || { echo "FAIL: the AppImage was not put beside the programs"; exit 1; }
[ "$(cat "$tmp/dest/usr/local/lib/remoteman/version")" = 0.9.2 ] || { echo "FAIL: the version was not updated"; exit 1; }
# A build of the source has neither: none is left behind.
rm "$tmp/payload/version"
RM_PAYLOAD="$tmp/payload" RM_UNITS="$root/packaging/systemd" RM_DESTDIR="$tmp/dest" sh "$root/scripts/install-daemon.sh" install >/dev/null
[ ! -e "$tmp/dest/usr/local/lib/remoteman/version" ] || { echo "FAIL: an install without a version kept the one before it"; exit 1; }
[ ! -e "$copy" ] || { echo "FAIL: an install without an AppImage kept the one before it"; exit 1; }
echo "PASS: lib/ and everything in it can be read by the session's user, and the version and the AppImage are kept"
