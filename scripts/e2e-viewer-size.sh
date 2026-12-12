#!/bin/sh
# The Linux viewer's picture size, with nothing real involved: a host in a throwaway headless
# Mutter with moving content, the viewer in a second one. The computer is one saved before new
# computers followed the window ("picture-lines=0"): it must be asked for the window's size and
# not the screen's. Then each size is picked from the session's Picture menu, and the host must
# be asked for it in the same session (a configure, no new connection) and send it.
#   scripts/e2e-viewer-size.sh
# The desktop this is started from stays out of it: a host that finds Hyprland (by this name, or
# as the only one running) would make its monitor there and not in the compositor started here.
export HYPRLAND_INSTANCE_SIGNATURE=none
root=$(dirname "$(dirname "$(readlink -f "$0")")")
export RM_ROOT="$root" RM_LOGS="${RM_LOGS:-$(mktemp -d)}" RM_PORT="${RM_PORT:-7798}"
mkdir -p "$RM_LOGS/vstate"
rm -f "$RM_LOGS/done" "$RM_LOGS/content.log" "$RM_LOGS"/drive.*
printf '[computer]\nname=old\naddress=127.0.0.1:%s\npicture-lines=0\n' "$RM_PORT" >"$RM_LOGS/vstate/viewer-computers"
dbus-run-session -- sh -c '
  bin="${RM_BIN:-$RM_ROOT/target/release}"
  mutter --headless --wayland --no-x11 --wayland-display rm-e2e >"$RM_LOGS/mutter.log" 2>&1 &
  mpid=$!
  sleep 2
  "$bin/remoteman-agent" --listen 127.0.0.1:$RM_PORT --pair --state "$RM_LOGS/state" >"$RM_LOGS/agent.log" 2>&1 &
  apid=$!
  ( while :; do env -u DISPLAY WAYLAND_DISPLAY=rm-e2e GDK_BACKEND=wayland GTK_A11Y=none python3 "$RM_ROOT/scripts/animate.py" >>"$RM_LOGS/content.log" 2>&1; sleep 1; done ) &
  cpid=$!
  n=0; while [ ! -e "$RM_LOGS/done" ] && [ $n -lt 240 ]; do sleep 0.5; n=$((n + 1)); done
  kill $cpid $apid 2>/dev/null; pkill -P $cpid 2>/dev/null; sleep 0.5; kill $mpid 2>/dev/null
  wait 2>/dev/null
' >/dev/null 2>&1 &
hpid=$!
sleep 3
dbus-run-session -- sh -c '
  bin="${RM_BIN:-$RM_ROOT/target/release}"
  mutter --headless --wayland --no-x11 --wayland-display rm-view --virtual-monitor 2560x1440@60 >"$RM_LOGS/mutter-view.log" 2>&1 &
  mpid=$!
  sleep 2
  # The menu, pressed as a person would: once the session is up, a size every six seconds.
  ( n=0; until grep -qs "^text: session" "$RM_LOGS"/drive.*.state || [ $n -ge 100 ]; do sleep 0.2; n=$((n + 1)); done
    sleep 5
    for size in "Up to 1080 lines" "This screen'"'"'s own" "The window'"'"'s size"; do
      for f in "$RM_LOGS"/drive.*.state; do d=${f%.state}; done
      echo "press Picture: $size" >>"$d"; sleep 6
    done ) &
  env -u DISPLAY WAYLAND_DISPLAY=rm-view GDK_BACKEND=wayland REMOTEMAN_UI_DRIVE="$RM_LOGS/drive" timeout 60 "$bin/remoteman" 127.0.0.1:$RM_PORT --pair --state "$RM_LOGS/vstate" --scale 1 --refresh 60 --quit-after 32 >"$RM_LOGS/viewer.log" 2>"$RM_LOGS/viewer.err"
  kill $mpid 2>/dev/null
  wait 2>/dev/null
' >/dev/null 2>&1
touch "$RM_LOGS/done"
wait $hpid
sed "s/\x1b\[[0-9;]*m//g" "$RM_LOGS/agent.log" >"$RM_LOGS/agent.txt"
grep -h "asking for a display\|picture size" "$RM_LOGS/viewer.err"
grep -o "client name.*screen=Display { width: [0-9]*, height: [0-9]*\|stream format width=[0-9]* height=[0-9]*" "$RM_LOGS/agent.txt"
fail=0
# What the host was asked for at the start: the window's picture, not the 2560x1440 screen.
first=$(grep -o "screen=Display { width: [0-9]*, height: [0-9]*" "$RM_LOGS/agent.txt" | head -1 | sed "s/[^0-9]*\([0-9]*\)[^0-9]*\([0-9]*\)/\1 \2/")
set -- $first
[ -n "$1" ] && [ "$1" -lt 2560 ] && [ "$2" -lt 1440 ] || { echo "the old computer was asked for $first, not for the window's size"; fail=1; }
[ "$(grep -c "client name" "$RM_LOGS/agent.txt")" = 1 ] || { echo "the sizes took a new connection"; fail=1; }
# The three sizes, in order, asked for and sent: 1080 lines of this 2560x1440 screen, the screen's
# own, then the window's (smaller than the screen). Before them the window's own size may be
# asked for once more, when the picture's place turned out smaller than the window was to be.
asked=$(grep -o "asking for a display of [0-9]* x [0-9]*" "$RM_LOGS/viewer.err" | sed "s/[^0-9]*\([0-9]*\) x \([0-9]*\)/\1x\2/" | tr "\n" " ")
last3=$(echo $asked | awk 'NF >= 3 { print $(NF-2), $(NF-1), $NF }')
set -- $last3
ww=${3%x*}; wh=${3#*x}
[ "$1" = 1920x1080 ] && [ "$2" = 2560x1440 ] && [ "${ww:-9999}" -lt 2560 ] && [ "${wh:-9999}" -lt 1440 ] || { echo "asked for: $asked (wanted 1920x1080, 2560x1440, then the window's size, last)"; fail=1; }
sent=$(grep -o "stream format width=[0-9]* height=[0-9]*" "$RM_LOGS/agent.txt" | sed "s/[^0-9]*\([0-9]*\)[^0-9]*\([0-9]*\)/\1x\2/" | uniq | tr "\n" " ")
case "$sent" in *"$last3 ") ;; *) echo "the host sent: $sent (wanted it to end with $last3)"; fail=1 ;; esac
grep -q "^remoteman: .*lost the computer\|panicked" "$RM_LOGS/viewer.err" && { echo "the viewer lost the session"; fail=1; }
echo "logs: $RM_LOGS"
[ $fail = 0 ] && echo "PASS: an old computer follows the window, and the Picture menu's sizes are asked for in the session"
exit $fail
