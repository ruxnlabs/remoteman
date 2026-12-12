#!/bin/sh
# The Linux viewer against a host somewhere else (another machine's test host), its window in a
# throwaway headless Mutter of its own: nothing is shown on the live desktop.
#   scripts/viewer-against.sh HOST:PORT [viewer options, e.g. --pair --size 3840x2160 --scale 1 --refresh 120 --quit-after 20]
# RM_LOGS: where the logs and the viewer's state go (kept between runs if given, so a pairing lasts).
# RM_MONITOR: the viewer's screen (3840x2160@120).
# The desktop this is started from stays out of it.
export HYPRLAND_INSTANCE_SIGNATURE=none
root=$(dirname "$(dirname "$(readlink -f "$0")")")
host="${1:?HOST:PORT}"
shift
logs="${RM_LOGS:-$(mktemp -d)}"
bin="${RM_BIN:-$root/target/release}"
mkdir -p "$logs"
dbus-run-session -- mutter --headless --wayland --no-x11 --wayland-display rm-against --virtual-monitor "${RM_MONITOR:-3840x2160@120}" >"$logs/mutter-view.log" 2>&1 &
vpid=$!
sleep 2
env -u DISPLAY WAYLAND_DISPLAY=rm-against GDK_BACKEND=wayland "$bin/remoteman" "$host" --state "$logs/state" "${@:---quit-after 10}" 2>"$logs/viewer.err"
rc=$?
# End the viewer's compositor (a child of that dbus-run-session), then the session itself.
pkill -P $vpid 2>/dev/null; kill $vpid 2>/dev/null; wait $vpid 2>/dev/null
echo "logs: $logs"
exit $rc
